//! Opening EVY: [`begin`] resolves the settings and takes the data folder, [`open`] opens what is in
//! it and spawns the engine. Each says which part failed.

use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::runtime_names::RuntimeKind;
use iroh::SecretKey;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use super::data_folder::{self, Folder};
use super::history::HistoryWorker;
use super::parts::EngineParts;
#[cfg(feature = "test-support")]
use super::parts::Observed;
use super::peers::PeerBook;
use super::scheduler::Scheduler;
use super::supervise::Runtime;
use super::tools_state::Tools;
use super::waiting_state::WaitingLine;
use super::{Core, Engine, EngineHandle, approval};
use crate::api::{Commands, HostSnapshot, ModelStatus, StartFailure, StartPart};
use crate::config::{Component, HostConfig, InUse, host_id as host_id_of};
use crate::deps;
use crate::host_rank::{self, HostRankSample};
use crate::log::LogSink;
#[cfg(feature = "test-support")]
use crate::runtime::RuntimeAdapter;
use crate::runtime::profiles;
use crate::store::{Store, settings_keys};
use crate::tools::ToolServer;

impl Engine {
    /// Start with the real parts: `PiAdapter::new(&config)`,
    /// `HermesAdapter::new(&config)`, `OllamaManager::for_host(..)`,
    /// `SyncConfig::from_host_config(&config)`, all on `config.settings`.
    ///
    /// What cannot open (data dir locked, a store, a bad key) is returned here; everything after
    /// that is reported through events and the snapshot. Must be called inside a tokio runtime (it
    /// spawns the engine loop).
    pub fn start(config: HostConfig) -> Result<EngineHandle, StartFailure> {
        let parts = |config: &HostConfig, tools: &ToolServer, store: &Arc<Store>| {
            Ok((EngineParts::real(config, tools, store)?, ()))
        };
        start_inner(config, parts).map(|(handle, ())| handle)
    }

    /// [`Self::start`], with what a test reads of the engine.
    #[cfg(feature = "test-support")]
    pub fn start_observed(config: HostConfig) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, EngineParts::without_tools)
    }

    /// [`Self::start_observed`], with each real adapter wrapped by `wrap`: for a test that stands
    /// between the engine and a real runtime, such as one that breaks the runtime's hook.
    #[cfg(feature = "test-support")]
    pub fn start_observed_wrapped(
        config: HostConfig,
        wrap: impl Fn(Arc<dyn RuntimeAdapter>) -> Arc<dyn RuntimeAdapter>,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |config, tools, store| {
            let mut parts = EngineParts::without_tools(config, tools, store)?;
            parts.adapters = (parts.adapters.into_iter())
                .map(|(kind, adapter)| (kind, wrap(adapter)))
                .collect();
            Ok(parts)
        })
    }

    #[cfg(feature = "test-support")]
    pub fn start_observed_as(
        config: HostConfig,
        owner: &deps::environment::HostEnvironment,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |config, tools, store| {
            EngineParts::for_owner(config, tools, store, owner)
        })
    }

    pub fn start_with(
        config: HostConfig,
        parts: EngineParts,
    ) -> Result<EngineHandle, StartFailure> {
        start_inner(config, |_, _, _| Ok((parts, ()))).map(|(handle, ())| handle)
    }

    /// [`Self::start_with`], with what a test reads of the engine.
    #[cfg(feature = "test-support")]
    pub fn start_with_observed(
        config: HostConfig,
        parts: EngineParts,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |_, _, _| Ok(parts))
    }
}

#[cfg(feature = "test-support")]
fn observed(
    config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> Result<EngineParts>,
) -> Result<(EngineHandle, Observed), StartFailure> {
    start_inner(config, |config, tools, store| {
        let mut parts = make_parts(config, tools, store)?;
        let (projected, inputs) = mpsc::unbounded_channel();
        parts.hooks.projected = Some(projected);
        Ok((parts, Observed::of(store, tools, inputs)))
    })
}

fn saved_runtime(store: &Store, db: &Path) -> Result<Option<RuntimeKind>, StartFailure> {
    let key = settings_keys::selected_runtime();
    let read = store.get_setting(key);
    let Some(word) = read.map_err(failed_at(StartPart::ChatStore, db))? else {
        return Ok(None);
    };
    match RuntimeKind::from_word(&word) {
        Some(kind) => Ok(Some(kind)),
        None => Err(StartFailure::new(
            StartPart::AgentChoice,
            &anyhow!("the saved setting {key} is {word:?}, which names no runtime"),
        )),
    }
}

/// Records each runtime's model identity. A change marks its cached sessions dirty, so its chats
/// are imported again.
fn reconcile_identities(store: &Store, config: &HostConfig, log: &LogSink) -> Result<()> {
    for kind in RuntimeKind::ALL {
        let current = profiles::identity(kind, config.settings.model());
        let invalidated = store
            .reconcile_runtime_identity(kind, &profiles::identity_key(kind), &current.digest(kind))
            .with_context(|| format!("recording the {kind} model identity"))?;
        if invalidated {
            log.info(
                Component::Engine,
                format!(
                    "{kind} now uses {} ({}): its chats are re-imported on their next turn",
                    current.model, current.provider
                ),
            );
        }
    }
    Ok(())
}

/// The two halves of the start, one after the other.
fn start_inner<T>(
    config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> Result<(EngineParts, T)>,
) -> Result<(EngineHandle, T), StartFailure> {
    let (config, folder) = begin(config)?;
    open(config, folder, make_parts)
}

/// Turns an error about `part`, whose file is `path`, into the failure of the start.
fn failed_at(part: StartPart, path: &Path) -> impl Fn(anyhow::Error) -> StartFailure {
    move |error| StartFailure::at(part, path, &error)
}

fn failed(part: StartPart) -> impl Fn(anyhow::Error) -> StartFailure {
    move |error| StartFailure::new(part, &error)
}

/// Checks the settings, and creates and locks the data folder. An invalid configuration is refused
/// before anything is created, bound or launched.
fn begin(mut config: HostConfig) -> Result<(HostConfig, Arc<Folder>), StartFailure> {
    config.validate().map_err(failed(StartPart::Settings))?;
    deps::registry().map_err(failed(StartPart::Settings))?;
    let layout = data_folder::create(&mut config)
        .map_err(|e| StartFailure::at(StartPart::DataFolder, &config.data_dir, &e))?;
    let folder = Folder::take(&layout).map_err(|e| {
        let part = if e.is::<InUse>() {
            StartPart::InUse
        } else {
            StartPart::DataFolder
        };
        StartFailure::at(part, &config.data_dir, &e)
    })?;
    Ok((config, Arc::new(folder)))
}

/// Opens the stores of `folder`, builds the parts and spawns the engine. The rest of the start is
/// [`Core::startup`], on the engine's task.
fn open<T>(
    config: HostConfig,
    folder: Arc<Folder>,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> Result<(EngineParts, T)>,
) -> Result<(EngineHandle, T), StartFailure> {
    let host = failed(StartPart::Host);
    let rt = tokio::runtime::Handle::try_current()
        .context("the engine must be started inside a tokio runtime")
        .map_err(&host)?;
    let layout = config.layout();
    let (db, permissions_db) = (layout.db(), layout.permissions_db());
    let chats = failed_at(StartPart::ChatStore, &db);
    let store = Store::open(&db, &config.settings.engine().store).map_err(&chats)?;
    let store = Arc::new(store);
    let saved = saved_runtime(&store, &db)?;
    let secret_key = layout.load_or_create_secret_key().map_err(&host)?;
    let (log, log_rx) = LogSink::channel();
    let (tool_server, tool_requests, permission_requests) =
        ToolServer::start(&config.settings, log.clone())
            .context("starting the host tool server")
            .map_err(&host)?;
    let (parts, extra) = make_parts(&config, &tool_server, &store).map_err(&host)?;
    for kind in RuntimeKind::ALL {
        if !parts.adapters.contains_key(&kind) {
            return Err(host(anyhow!("no adapter for {kind}")));
        }
    }

    let selected = config
        .runtime
        .or(saved)
        .unwrap_or(config.settings.host().default_runtime());
    reconcile_identities(&store, &config, &log).map_err(&chats)?;
    if let Some(kind) = config.runtime
        && saved != Some(kind)
        && let Err(e) = store.set_setting(settings_keys::selected_runtime(), kind.as_str())
    {
        log.warn(
            Component::Engine,
            format!("could not save the selected runtime: {e:#}"),
        );
    }

    let mut snap =
        first_snapshot(&config, &secret_key, &store, &parts, selected).map_err(&chats)?;
    let max_waiting = config.settings.engine().limits.max_waiting;
    let mut waiting = WaitingLine::open(store.clone(), max_waiting).map_err(&chats)?;
    snap.waiting = waiting.changed().unwrap_or_default();
    let (snapshot_tx, snapshot_rx) = watch::channel(snap.clone());
    let (commands_tx, commands) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let (tasks_tx, tasks_rx) = mpsc::unbounded_channel();
    let (done_tx, done_rx) = oneshot::channel();
    let host_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.host_log())
        .with_context(|| format!("opening {}", layout.host_log().display()))
        .map_err(failed_at(StartPart::DataFolder, &layout.host_log()))?;
    let permissions = approval::open_permissions(&config, &log, parts.clock.now_ms())
        .map_err(failed_at(StartPart::PermissionStore, &permissions_db))?;
    // Serves saved chats from now on, while startup below runs.
    let (history_tx, history_rx) = mpsc::unbounded_channel();
    let gate = parts.hooks.history_gate.clone();
    let history = HistoryWorker::start(store.clone(), &permissions, gate, history_rx, log.clone());
    let scheduler = Scheduler::new(&config.settings.engine().scheduler, &parts.clock);
    let first_check = config.settings.engine().tool_updates.first_check_after;
    let first_check = parts.clock.now() + first_check;
    let known_updates = store.tool_updates().map_err(&chats)?;
    let mut tasks = JoinSet::new();
    let core = Core {
        host_rank: watch_rank(&config, &parts, &mut tasks),
        peers: PeerBook::new(store.clone(), snap.host_id.clone(), &config),
        host_id: snap.host_id.clone(),
        config,
        store_feed: store.subscribe(),
        store,
        adapters: parts.adapters,
        model: parts.model,
        hooks: parts.hooks,
        clock: parts.clock,
        folder: Some(folder),
        log,
        commands,
        tasks_tx,
        tasks_rx,
        log_rx,
        peers_rx: None,
        model_rx: None,
        events,
        snapshot_tx,
        snap,
        host_log,
        host_log_failed: false,
        sync: None,
        tasks,
        last_op: 0,
        selected,
        kind: selected,
        runtime: Runtime::Stopped,
        turn: None,
        waiting,
        steer_reader: parts.steer,
        switch: None,
        restart_failures: 0,
        closing: None,
        stop: None,
        commands_closed: false,
        refresh_at: None,
        store_changed: false,
        context_warned: None,
        scheduler,
        tools: Tools::new(parts.tools, &known_updates, first_check),
        tool_server,
        tool_requests,
        permission_requests,
        approvals: approval::Services::new(permissions, parts.intent, parts.pages),
        launched: None,
        history,
    };
    rt.spawn(core.run(secret_key, parts.sync, parts.classifier, done_tx));

    let handle = EngineHandle {
        commands: Commands::new(commands_tx),
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    Ok((handle, extra))
}

/// What the app shows before the engine's first step.
fn first_snapshot(
    config: &HostConfig,
    key: &SecretKey,
    store: &Store,
    parts: &EngineParts,
    selected: RuntimeKind,
) -> Result<HostSnapshot> {
    let mut snap = HostSnapshot::new(host_id_of(key), &config.name, &config.data_dir, selected);
    snap.model = ModelStatus::for_settings(&config.settings);
    snap.runtime.description = Some(parts.adapters[&selected].describe());
    snap.counts = store.counts().context("counting the saved chats")?;
    snap.cursors = store.cursors().context("reading the sync cursors")?;
    Ok(snap)
}

/// The rank of this computer: a test's own, or the one a task of `tasks` measures.
fn watch_rank(
    config: &HostConfig,
    parts: &EngineParts,
    tasks: &mut JoinSet<()>,
) -> watch::Receiver<Option<HostRankSample>> {
    let fixed = parts.hooks.host_rank;
    let (measured, rank) = watch::channel(fixed.map(|rank| HostRankSample {
        rank,
        ..Default::default()
    }));
    if fixed.is_none() {
        let settings = config.settings.engine().host_rank.clone();
        tasks.spawn(host_rank::monitor(settings, measured));
    }
    rank
}
