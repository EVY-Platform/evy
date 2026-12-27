//! Opening EVY: [`begin`] checks the settings and takes the data folder, [`open`] opens what is in
//! it and spawns the engine. Each says which part failed.
//!
//! [`Engine::starter`] does both in a task of its own, once for each [`StartRequest::Start`], so the
//! window is there before anything is opened. The task keeps the data folder from the first
//! attempt that takes it until the process ends. Everything else is opened again by each attempt.

use std::any::Any;
use std::fs::{File, OpenOptions};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use anyhow::{Context as _, Result, anyhow};
#[cfg(feature = "test-support")]
use evy_contracts::parts::{FixKind, PartId};
use evy_contracts::runtime_names::RuntimeKind;
use iroh::SecretKey;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::accounts_state::Accounts;
use super::browser_state::BrowserState;
use super::data_folder::{self, Folder};
#[cfg(feature = "test-support")]
use super::fixes_state::FixHandler;
use super::fixes_state::Fixes;
use super::grants::PermissionStore;
use super::health_state::Health;
use super::history::HistoryWorker;
use super::local_model::with_saved_pair;
use super::model_fixes;
use super::pair_state::Choosing;
use super::parts::EngineParts;
#[cfg(feature = "test-support")]
use super::parts::Observed;
use super::peers::PeerBook;
use super::scheduler::Scheduler;
#[cfg(feature = "test-support")]
use super::scripts::ScriptedGoogle;
use super::standing_state::Standing;
use super::step_checker_state::StepChecker;
use super::supervise::Runtime;
use super::tools_state::Tools;
use super::waiting_state::WaitingLine;
use super::{Clock, Core, Engine, EngineHandle, approval, panic_message};
use crate::api::model::ModelStatus;
use crate::api::{
    Commands, Draft, HostSnapshot, StartCause, StartFailure, StartPart, StartRequest, StoreName,
};
use crate::channel;
use crate::config::{EngineSettings, HostConfig, InUse, NoHomeFolder, host_id as host_id_of};
use crate::deps;
use crate::fresh::now_ms;
use crate::host_rank::{self, HostRankSample};
use crate::log::LogSink;
#[cfg(feature = "test-support")]
use crate::runtime::RuntimeAdapter;
use crate::store::{Store, settings_keys};
use crate::tools::ToolServer;

/// The window's ends of a starter: its requests, their results in order, of which the last one is the
/// state of EVY, and the drafts in the data folder.
type StarterEnds<H> = (
    mpsc::UnboundedSender<StartRequest>,
    mpsc::UnboundedReceiver<Result<H, StartFailure>>,
    watch::Receiver<Vec<Draft>>,
);

impl Engine {
    /// Spawns the task that opens EVY when it is asked to, and returns before anything is read or
    /// opened: also the settings, which `config` resolves for each attempt. Must be called inside a
    /// tokio runtime.
    pub fn starter(
        config: impl Fn() -> Result<HostConfig> + Send + 'static,
    ) -> StarterEnds<EngineHandle> {
        spawn_starter(
            config,
            |config, _, store| Ok((EngineParts::real(config, store)?, ())),
            |handle, ()| handle,
        )
    }

    /// [`Self::starter`] with the parts `make_parts` gives each attempt, and with what a test
    /// reads of each engine.
    #[cfg(feature = "test-support")]
    pub fn starter_with(
        config: impl Fn() -> Result<HostConfig> + Send + 'static,
        make_parts: impl Fn(&HostConfig, &Arc<Store>) -> EngineParts + Send + 'static,
    ) -> StarterEnds<(EngineHandle, Observed)> {
        let observe = move |config: &HostConfig, tools: &ToolServer, store: &Arc<Store>| {
            Ok(observe(make_parts(config, store), tools, store))
        };
        spawn_starter(config, observe, |handle, observed| (handle, observed))
    }

    /// Start with the real parts: `PiAdapter::new(&config)`,
    /// `HermesAdapter::new(&config)`, `OllamaManager::for_host(..)`,
    /// `SyncConfig::from_host_config(&config)`, all on `config.settings`.
    ///
    /// What cannot open (data dir locked, a store, a bad key) is returned here; everything after
    /// that is reported through events and the snapshot. Must be called inside a tokio runtime (it
    /// spawns the engine loop).
    pub fn start(config: HostConfig) -> Result<EngineHandle, StartFailure> {
        let parts = |config: &HostConfig, _: &ToolServer, store: &Arc<Store>| {
            Ok((EngineParts::real(config, store)?, ()))
        };
        start_inner(config, parts).map(|(handle, ())| handle)
    }

    /// [`Self::start`], with what a test reads of the engine.
    #[cfg(feature = "test-support")]
    pub fn start_observed(config: HostConfig) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, EngineParts::without_tools)
    }

    /// [`Self::start_observed`], with each real adapter wrapped by `wrap`: for a test that stands
    /// between the engine and a real runtime, such as one that breaks the runtime's hook. EVY stays on
    /// that runtime and tells of it: the other agent does not stand in.
    #[cfg(feature = "test-support")]
    pub fn start_observed_wrapped(
        config: HostConfig,
        wrap: impl Fn(Arc<dyn RuntimeAdapter>) -> Arc<dyn RuntimeAdapter>,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |config, store| {
            let mut parts = EngineParts::without_tools(config, store)?;
            parts.adapters = (parts.adapters.into_iter())
                .map(|(kind, adapter)| (kind, wrap(adapter)))
                .collect();
            let stays = |kind| (PartId::agent(kind), FixKind::OtherAgent, FixHandler::TellMe);
            parts.hooks.fixes.extend(RuntimeKind::ALL.map(stays));
            Ok(parts)
        })
    }

    /// [`Self::start_observed`], with a test's own server in Google's place.
    #[cfg(feature = "test-support")]
    pub fn start_observed_with_google(
        config: HostConfig,
        google: ScriptedGoogle,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |config, store| {
            let mut parts = EngineParts::without_tools(config, store)?;
            parts.hooks.google = Some(google);
            Ok(parts)
        })
    }

    #[cfg(feature = "test-support")]
    pub fn start_observed_as(
        config: HostConfig,
        owner: &deps::environment::HostEnvironment,
    ) -> Result<(EngineHandle, Observed), StartFailure> {
        observed(config, |config, store| {
            EngineParts::for_owner(config, store, owner)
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
        observed(config, |_, _| Ok(parts))
    }
}

#[cfg(feature = "test-support")]
fn observed(
    config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &Arc<Store>) -> Result<EngineParts>,
) -> Result<(EngineHandle, Observed), StartFailure> {
    let (config, folder) = begin(config, None)?;
    let opened = open(config, folder, |config, tools, store| {
        let parts = make_parts(config, store)?;
        Ok(observe(parts, tools, store))
    })?;
    let mut observed = opened.extra;
    observed.ended = Some(opened.running.ended);
    Ok((opened.handle, observed))
}

#[cfg(feature = "test-support")]
fn observe(
    mut parts: EngineParts,
    tools: &ToolServer,
    store: &Arc<Store>,
) -> (EngineParts, Observed) {
    let (projected, inputs) = mpsc::unbounded_channel();
    parts.hooks.projected = Some(projected);
    (parts, Observed::of(store, tools, inputs))
}

/// An engine that was started.
struct Opened<T> {
    handle: EngineHandle,
    extra: T,
    running: Running,
}

/// What the starter keeps of an engine it started.
struct Running {
    /// Resolves when the engine is gone: `Some` when a required part failed.
    ended: oneshot::Receiver<Option<StartFailure>>,
    /// Cancelled when nobody uses the chat store any more. The permission store closes with the engine
    /// and its history reader, before `ended`.
    closed: CancellationToken,
    /// Stops the engine.
    failures: mpsc::UnboundedSender<StartFailure>,
}

/// What the starter keeps between attempts.
struct Kept {
    /// From the first attempt that takes it, until the starter ends.
    folder: Mutex<Option<Arc<Folder>>>,
    /// Drafts that are not in the local file, because there is none yet or it cannot be written.
    unsaved: Mutex<Vec<Draft>>,
    /// The drafts in the local file.
    saved: watch::Sender<Vec<Draft>>,
}

impl Kept {
    fn folder(&self) -> Option<Arc<Folder>> {
        (self.folder.lock().unwrap_or_else(PoisonError::into_inner)).clone()
    }

    fn keep(&self, folder: Arc<Folder>) {
        *(self.folder.lock().unwrap_or_else(PoisonError::into_inner)) = Some(folder);
    }

    /// Saves `draft`, if any, with those that could not be saved before, and shows what is saved.
    /// Without a data folder they all wait here for one.
    fn save(&self, draft: Option<Draft>) -> Result<(), StartFailure> {
        // Held over the write: a later draft for the same place must be written later.
        let mut unsaved = (self.unsaved.lock()).unwrap_or_else(PoisonError::into_inner);
        unsaved.extend(draft);
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        let local = &folder.local;
        (local.save_drafts(&unsaved)).map_err(|e| local.failed(&e))?;
        unsaved.clear();
        self.saved.send_replace(local.drafts());
        Ok(())
    }
}

/// What I asked to be done with a start.
enum Before {
    Nothing,
    MoveAside(StoreName),
    Choose(RuntimeKind),
}

/// One attempt, made on a blocking thread.
type Attempt<H> = Box<dyn FnMut(&Kept, Before) -> Attempted<H> + Send>;
/// The attempt back, and what came of it.
type Made<H> = (Attempt<H>, Attempted<H>);
type Attempted<H> = Result<(H, Running), StartFailure>;

fn spawn_starter<T: 'static, H: Send + 'static>(
    config: impl Fn() -> Result<HostConfig> + Send + 'static,
    make_parts: impl Fn(&HostConfig, &ToolServer, &Arc<Store>) -> Result<(EngineParts, T)>
    + Send
    + 'static,
    hand_over: impl Fn(EngineHandle, T) -> H + Send + 'static,
) -> StarterEnds<H> {
    let (requests_tx, requests) = mpsc::unbounded_channel();
    let (results, results_rx) = mpsc::unbounded_channel();
    let (saved, drafts) = watch::channel(Vec::new());
    // What was given at launch is for the first EVY that runs. I may choose another there.
    let mut started = false;
    let attempt: Attempt<H> = Box::new(move |kept, before| {
        let mut config = config().map_err(|e| unresolved(&e))?;
        config.runtime = match before {
            Before::Choose(kind) => Some(kind),
            _ => config.runtime.filter(|_| !started),
        };
        let (config, folder) = begin(config, kept.folder())?;
        kept.keep(folder.clone());
        kept.save(None)?;
        match before {
            Before::Nothing | Before::Choose(_) => {}
            Before::MoveAside(store) => folder.start_fresh(&config.layout(), store, now_ms())?,
        }
        let opened = open(config, folder, &make_parts)?;
        started = true;
        Ok((hand_over(opened.handle, opened.extra), opened.running))
    });
    let kept = Kept {
        folder: Mutex::default(),
        unsaved: Mutex::default(),
        saved,
    };
    let starter = Starter {
        requests,
        results,
        step: Step::Idle(attempt),
        kept: Arc::new(kept),
    };
    tokio::spawn(starter.run());
    (requests_tx, results_rx, drafts)
}

/// The task behind [`Engine::starter`].
struct Starter<H> {
    requests: mpsc::UnboundedReceiver<StartRequest>,
    results: mpsc::UnboundedSender<Result<H, StartFailure>>,
    step: Step<H>,
    kept: Arc<Kept>,
}

enum Step<H> {
    /// Nothing is open but the data folder.
    Idle(Attempt<H>),
    Opening(JoinHandle<Made<H>>),
    Running(Attempt<H>, Running),
    /// The engine stopped because of the failure. Something may still use its stores.
    Closing(Attempt<H>, StartFailure, CancellationToken),
    /// The attempt itself was lost.
    Broken,
}

impl<H: Send + 'static> Starter<H> {
    /// Ends when the window is gone and nothing it started runs any more.
    async fn run(mut self) {
        let mut window = true;
        while window || !matches!(self.step, Step::Idle(_) | Step::Broken) {
            tokio::select! {
                request = self.requests.recv(), if window => match request {
                    Some(StartRequest::Start) => self.start(Before::Nothing),
                    Some(StartRequest::StartFresh(store)) => self.start(Before::MoveAside(store)),
                    Some(StartRequest::ChooseAgent(kind)) => self.start(Before::Choose(kind)),
                    Some(StartRequest::SaveDraft(draft)) => self.save(draft).await,
                    None => window = false,
                },
                moved = Self::moved(&mut self.step) => {
                    if let Some(result) = moved {
                        channel::tell(&self.results, result);
                    }
                }
            }
        }
    }

    fn start(&mut self, before: Before) {
        self.step = match std::mem::replace(&mut self.step, Step::Broken) {
            Step::Idle(mut attempt) => {
                let kept = self.kept.clone();
                Step::Opening(tokio::task::spawn_blocking(move || {
                    let made = catch_unwind(AssertUnwindSafe(|| attempt(&kept, before)));
                    let made = made.unwrap_or_else(|panic| Err(panicked(panic.as_ref())));
                    (attempt, made)
                }))
            }
            busy => busy,
        };
    }

    async fn save(&mut self, draft: Draft) {
        let kept = self.kept.clone();
        let saved = tokio::task::spawn_blocking(move || kept.save(Some(draft))).await;
        let saved = saved.unwrap_or_else(|e| Err(StartFailure::new(StartPart::Host, &e.into())));
        let Err(failure) = saved else {
            return;
        };
        match &self.step {
            // It says so when it has stopped.
            Step::Running(_, engine) => channel::tell(&engine.failures, failure),
            Step::Idle(_) | Step::Broken => channel::tell(&self.results, Err(failure)),
            // The next draft tries again, and the failure on its way is told first.
            Step::Opening(_) | Step::Closing(..) => {}
        }
    }

    /// Waits until the step ends, and takes the next one. Returns what there is to tell the window.
    async fn moved(step: &mut Step<H>) -> Option<Result<H, StartFailure>> {
        // Nothing is taken out of `step` before the wait is over: a request can come first.
        let failure = match step {
            Step::Idle(_) | Step::Broken => std::future::pending().await,
            Step::Opening(work) => {
                let made = work.await;
                return Some(Self::opened(step, made));
            }
            Step::Running(_, engine) => (&mut engine.ended).await.unwrap_or_else(|_| {
                let error = anyhow!("the engine ended without saying why");
                Some(StartFailure::new(StartPart::Host, &error))
            }),
            Step::Closing(_, failure, closed) => {
                closed.cancelled().await;
                Some(failure.clone())
            }
        };
        let (next, told) = match (std::mem::replace(step, Step::Broken), failure) {
            (Step::Running(attempt, engine), Some(failure)) => {
                (Step::Closing(attempt, failure, engine.closed), None)
            }
            (Step::Running(attempt, _) | Step::Closing(attempt, ..), failure) => {
                (Step::Idle(attempt), failure)
            }
            (other, failure) => (other, failure),
        };
        *step = next;
        told.map(Err)
    }

    fn opened(
        step: &mut Step<H>,
        made: Result<Made<H>, tokio::task::JoinError>,
    ) -> Result<H, StartFailure> {
        match made {
            Ok((attempt, Ok((handle, engine)))) => {
                *step = Step::Running(attempt, engine);
                Ok(handle)
            }
            Ok((attempt, Err(failure))) => {
                *step = Step::Idle(attempt);
                Err(failure)
            }
            Err(e) => {
                *step = Step::Broken;
                Err(StartFailure::new(StartPart::Host, &e.into()))
            }
        }
    }
}

/// The settings of a start did not resolve.
fn unresolved(error: &anyhow::Error) -> StartFailure {
    let failure = StartFailure::new(StartPart::Settings, error);
    if error.is::<NoHomeFolder>() {
        failure.because(StartCause::NoHomeFolder)
    } else {
        failure
    }
}

fn panicked(panic: &(dyn Any + Send)) -> StartFailure {
    let error = anyhow!("starting EVY panicked: {}", panic_message(panic));
    StartFailure::new(StartPart::Host, &error)
}

/// The runtime I chose for this start, which replaces the saved one whatever that is. Else the saved
/// one, or the default one when none was saved.
fn choose_runtime(
    config: &HostConfig,
    store: &Store,
    db: &Path,
) -> Result<RuntimeKind, StartFailure> {
    let key = settings_keys::selected_runtime();
    let failed = failed_at(StartPart::ChatStore, db);
    let saved = store.get_setting(key).map_err(&failed)?;
    let chosen = match (config.runtime, &saved) {
        (Some(kind), _) => kind,
        (None, None) => config.settings.host().default_runtime(),
        (None, Some(word)) => {
            return RuntimeKind::from_word(word).ok_or_else(|| {
                let error = anyhow!("the saved runtime selection is {word:?}");
                StartFailure::new(StartPart::AgentChoice, &error)
                    .because(StartCause::UnknownAgent(word.clone()))
            });
        }
    };
    (store.set_setting(key, chosen.as_str())).map_err(&failed)?;
    Ok(chosen)
}

/// The two halves of the start, one after the other.
fn start_inner<T>(
    config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> Result<(EngineParts, T)>,
) -> Result<(EngineHandle, T), StartFailure> {
    let (config, folder) = begin(config, None)?;
    let opened = open(config, folder, make_parts)?;
    Ok((opened.handle, opened.extra))
}

/// Turns an error about `part`, whose file is `path`, into the failure of the start.
fn failed_at(part: StartPart, path: &Path) -> impl Fn(anyhow::Error) -> StartFailure {
    move |error| StartFailure::at(part, path, &error)
}

fn failed(part: StartPart) -> impl Fn(anyhow::Error) -> StartFailure {
    move |error| StartFailure::new(part, &error)
}

/// Checks the settings, and creates and locks the data folder unless it is `held` already. An invalid
/// configuration is refused before anything is created, bound or launched.
fn begin(
    mut config: HostConfig,
    held: Option<Arc<Folder>>,
) -> Result<(HostConfig, Arc<Folder>), StartFailure> {
    config.validate().map_err(failed(StartPart::Settings))?;
    deps::registry().map_err(failed(StartPart::Settings))?;
    let layout = data_folder::create(&mut config)
        .map_err(|e| StartFailure::at(StartPart::DataFolder, &config.data_dir, &e))?;
    if let Some(folder) = held {
        return Ok((config, folder));
    }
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

/// EVY needs one for each runtime.
fn check_adapters(parts: &EngineParts) -> Result<()> {
    let mut kinds = RuntimeKind::ALL.into_iter();
    match kinds.find(|kind| !parts.adapters.contains_key(kind)) {
        Some(kind) => Err(anyhow!("no adapter for {kind}")),
        None => Ok(()),
    }
}

fn open_permissions(
    folder: &Folder,
    path: &Path,
    settings: &EngineSettings,
    chats: &Store,
) -> Result<PermissionStore, StartFailure> {
    folder.open_store(
        StoreName::Permissions,
        path,
        |path| {
            // Before there is a new one, so that no crash leaves a step that looks as if it did not start.
            chats.doubt_operations()?;
            Ok(PermissionStore::create_at(path, &settings.permissions)?)
        },
        |path| {
            Ok(PermissionStore::open_existing_at(
                path,
                &settings.permissions,
            )?)
        },
    )
}

/// Opens the stores of `folder`, builds the parts and spawns the engine. The rest of the start is
/// [`Core::startup`], on the engine's task.
fn open<T>(
    mut config: HostConfig,
    folder: Arc<Folder>,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> Result<(EngineParts, T)>,
) -> Result<Opened<T>, StartFailure> {
    let host = failed(StartPart::Host);
    let rt = tokio::runtime::Handle::try_current()
        .context("the engine must be started inside a tokio runtime")
        .map_err(&host)?;
    let layout = config.layout();
    let (db, permissions_db) = (layout.db(), layout.permissions_db());
    let chats = failed_at(StartPart::ChatStore, &db);
    let settings = config.settings.engine().clone();
    let store = folder.open_store(
        StoreName::Chat,
        &db,
        |path| Store::create(path, &settings.store),
        |path| Store::open_existing(path, &settings.store),
    )?;
    let store = Arc::new(store);
    config.settings = with_saved_pair(&config.settings, &store).map_err(&chats)?;
    let permissions = open_permissions(&folder, &permissions_db, &settings, &store)?;
    let selected = choose_runtime(&config, &store, &db)?;
    let standing = Standing::open(&store, selected).map_err(&chats)?;
    let in_use = standing.agent().map_or(selected, |other| other.agent);
    let secret_key = layout.load_or_create_secret_key().map_err(&host)?;
    let (log, log_rx) = LogSink::channel();
    let (tool_server, tool_requests, permission_requests) =
        ToolServer::start(&config.settings, log.clone())
            .context("starting the host tool server")
            .map_err(&host)?;
    let (parts, extra) = make_parts(&config, &tool_server, &store).map_err(&host)?;
    let clock = parts.clock.clone();
    tool_server.keep_time(move || clock.now());
    check_adapters(&parts).map_err(&host)?;
    let makers = parts.makers();
    let accounts = Accounts::open(&parts, &store).map_err(&chats)?;
    tool_server.use_google(accounts.google.clone());

    let peers = PeerBook::open(folder.clone(), host_id_of(&secret_key), &config)?;
    let mut snap = first_snapshot(&config, &secret_key, &store, &parts, in_use).map_err(&chats)?;
    snap.selected_runtime = selected;
    snap.standing_in = standing.agent().cloned();
    let max_waiting = config.settings.engine().limits.max_waiting;
    let mut waiting = WaitingLine::open(store.clone(), max_waiting).map_err(&chats)?;
    snap.waiting = waiting.changed().unwrap_or_default();
    let (snapshot_tx, snapshot_rx) = watch::channel(snap.clone());
    let (commands_tx, commands) = mpsc::unbounded_channel();
    let (failures_tx, failures) = mpsc::unbounded_channel();
    let closed = store.closed();
    let (events, events_rx) = mpsc::unbounded_channel();
    let (tasks_tx, tasks_rx) = mpsc::unbounded_channel();
    let (done_tx, done_rx) = oneshot::channel();
    let (ended_tx, ended) = oneshot::channel();
    let host_log = open_host_log(&layout.host_log())?;
    approval::recover_permissions(&permissions, &log, parts.clock.now_ms())
        .map_err(failed_at(StartPart::PermissionStore, &permissions_db))?;
    let checker = StepChecker::new(parts.classifier.clone());
    let (model_failure, mut own) = model_fixes::open(&parts.model, config.settings.model());
    own.extend(checker.fixes());
    let mut fixes = Fixes::open(own, &parts.hooks, &store, &snap.messages).map_err(&chats)?;
    let browser = BrowserState::new();
    fixes.handlers.register_need(browser.server_need());
    let known_updates = store.tool_updates().map_err(&chats)?;
    // Serves saved chats from now on, while startup below runs.
    let (history_tx, history_rx) = mpsc::unbounded_channel();
    let history = HistoryWorker::start(
        store.clone(),
        &permissions,
        parts.hooks.history_gate.clone(),
        history_rx,
        failures_tx.clone(),
        log.clone(),
    );
    let scheduler = Scheduler::new(&settings.scheduler, &parts.clock);
    let first_check = parts.clock.now() + settings.tool_updates.first_check_after;
    let mut tasks = JoinSet::new();
    let core = Core {
        health: Health::new(parts.checks.clone(), first_look(&config, &parts.clock)),
        host_rank: watch_rank(&config, &parts, &mut tasks),
        peers,
        host_id: snap.host_id.clone(),
        config,
        store_feed: store.subscribe(),
        store,
        adapters: parts.adapters,
        model: parts.model,
        hooks: parts.hooks,
        clock: parts.clock,
        folder,
        log,
        commands,
        failures_tx: failures_tx.clone(),
        failures,
        tasks_tx,
        tasks_rx,
        log_rx,
        peers_rx: None,
        model_rx: None,
        model_failure,
        browser,
        events,
        snapshot_tx,
        snap,
        host_log,
        host_log_failed: false,
        sync: None,
        tasks,
        last_op: 0,
        selected,
        standing,
        kind: in_use,
        runtime: Runtime::Stopped,
        turn: None,
        waiting,
        steer_reader: parts.steer,
        makers,
        choosing: Choosing::default(),
        switch: None,
        restart_failures: 0,
        closing: None,
        stop: OnceLock::new(),
        commands_closed: false,
        refresh_at: None,
        store_changed: false,
        scheduler,
        tools: Tools::new(parts.tools, &known_updates, first_check),
        accounts,
        fixes,
        tool_server,
        tool_requests,
        permission_requests,
        approvals: approval::Services::new(permissions, parts.intent, parts.pages),
        checker,
        launched: None,
        trial: None,
        history,
    };
    rt.spawn(core.run(secret_key, parts.sync, done_tx, ended_tx));

    let handle = EngineHandle {
        commands: Commands::new(commands_tx),
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    Ok(Opened {
        handle,
        extra,
        running: Running {
            ended,
            closed,
            failures: failures_tx,
        },
    })
}

fn open_host_log(path: &Path) -> Result<File, StartFailure> {
    (OpenOptions::new().create(true).append(true).open(path))
        .with_context(|| format!("opening {}", path.display()))
        .map_err(failed_at(StartPart::DataFolder, path))
}

/// When the parts are looked at for the first time after their full check.
fn first_look(config: &HostConfig, clock: &Clock) -> Instant {
    clock.now() + config.settings.model().timing().poll_interval
}

/// What the app shows before the engine's first step.
fn first_snapshot(
    config: &HostConfig,
    key: &SecretKey,
    store: &Store,
    parts: &EngineParts,
    in_use: RuntimeKind,
) -> Result<HostSnapshot> {
    let mut snap = HostSnapshot::new(host_id_of(key), &config.name, &config.data_dir, in_use);
    snap.model = ModelStatus::for_settings(&config.settings);
    snap.model_use.show(config.settings.model());
    snap.sources.show(config.settings.model());
    snap.runtime.description = Some(parts.adapters[&in_use].describe());
    snap.counts = store.counts().context("counting the saved chats")?;
    snap.cursors = store.cursors().context("reading the sync cursors")?;
    snap.messages = store.open_messages()?;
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
