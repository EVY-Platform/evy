//! The engine: one `select!` loop that owns all host state (`Core`).
//!
//! - **Startup:** validate the configuration → take the lock → open the store → load or create
//!   the secret key → start sync → `cleanup()` both adapters → start the model manager, unless
//!   the saved runtime refuses its settings → `prepare` + `start` the saved runtime. A model
//!   identity change marks each runtime's cached sessions dirty before any can be reused.
//! - **One turn at a time per host** (`turn.rs`). A prompt sent while `Busy` is rejected.
//! - **The loop never waits.** Long work (prepare, start, stop, import, load) runs in spawned
//!   tasks that report back as `TaskMsg`s tagged with an operation id, so `CancelTurn` is always
//!   handled promptly and a late answer for an abandoned operation is recognised and dropped.
//! - **Snapshot:** recomputed after every input and published only when it changed. Store counts,
//!   cursors, peers and `Event::StoreChanged` are refreshed at most every
//!   [`EngineSettings::refresh_interval`], so a sync backlog of thousands of records does not
//!   rebuild the snapshot per record.
//! - **Elsewhere:** starting, stopping and restarting the runtime in `supervise.rs`, runtime
//!   switches in `switch.rs`, peers in `peers.rs`, saved chats and permission history in
//!   `history.rs`, native tool calls in `approval.rs` and `hooks.rs`.
//! - **Shutdown:** cancel the active turn and wait up to [`EngineSettings::shutdown_turn_wait`] →
//!   shut down the ACP connection → `stop()` both adapters → close sync → stop the history worker
//!   → release the lock → resolve `done`. Ollama keeps running.
//! - **Host death:** dropping every `commands` sender before `Shutdown` stops the engine
//!   abruptly, as if the process died: in-flight work is aborted, the ACP child is killed, nothing
//!   more is committed, the history worker stops as on shutdown, the lock is released and `done`
//!   resolves. After `Shutdown` the graceful stop carries on with no sender left.
//!
//! [`EngineSettings::refresh_interval`]: crate::config::EngineSettings::refresh_interval
//! [`EngineSettings::shutdown_turn_wait`]: crate::config::EngineSettings::shutdown_turn_wait

mod approval;
mod classifier;
mod clock;
pub(crate) mod facts;
pub(crate) mod grants;
mod history;
mod hooks;
pub(crate) mod intent;
pub(crate) mod operations;
mod parts;
mod peers;
pub(crate) mod policy;
#[cfg(feature = "test-support")]
mod records;
mod scheduler;
#[cfg(feature = "test-support")]
pub mod scripts;
mod supervise;
mod switch;
mod texts;
mod turn;

/// Where `scripts/fetch-classifier.sh` puts the native library, for tests.
#[cfg(feature = "test-support")]
pub use classifier::fetched_library_dir;
pub use classifier::reference as permission_reference;
pub use clock::Clock;
#[cfg(feature = "test-support")]
pub use clock::ClockHand;
pub use history::Gate;
pub use parts::{EngineHooks, EngineParts, Projected};
#[cfg(feature = "test-support")]
pub use parts::{HookWatch, Observed};
#[cfg(feature = "test-support")]
pub use records::{AuditRecord, PermissionRecords};

use std::any::Any;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use futures::FutureExt as _;
use iroh::SecretKey;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::acp::{AcpConnection, TurnEvent};
use crate::api::{ActiveTurn, Command, Event, HistoryRequest, HostSnapshot};
use crate::config::{Component, HostConfig, HostLock, host_id as host_id_of, short_id};
use crate::host_rank::{self, HostRankSample};
use crate::log::{LogLine, LogSink};
use crate::model::ModelManager;
use crate::record::Record;
use crate::runtime::install::HostEnvironment;
use crate::runtime::process::LeftRunning;
use crate::runtime::{RuntimeAdapter, StartedRuntime, profiles};
use crate::runtime_names::RuntimeKind;
use crate::store::{Store, settings_keys};
use crate::sync::{SyncConfig, SyncService};
use crate::tools::permissions::{self as tools_permissions, HookRequest, PermissionReceiver};
use crate::tools::{ToolRequest, ToolServer};

/// The embedded resources of the engine's private modules, for `contracts::force_all`.
#[cfg(test)]
pub(crate) fn force_contracts() {
    use std::sync::LazyLock;
    LazyLock::force(&policy::table::PERMISSIONS);
    LazyLock::force(&grants::PERMISSION_STORE);
    LazyLock::force(&intent::contract::INTENT);
    LazyLock::force(&intent::contract::PAGE_SUBJECT);
    LazyLock::force(&facts::TOOL_FACTS);
    LazyLock::force(&TEXT);
    classifier::force_contracts();
}

use history::HistoryWorker;
use parts::ClassifierSource;
use peers::PeerBook;
use scheduler::Scheduler;
use supervise::{AfterStop, Runtime, StartReason};
use switch::Switch;
use texts::TEXT;
use turn::{SessionReady, Turn};

#[derive(Debug)]
pub struct EngineHandle {
    /// Dropping every sender before `Command::Shutdown` stops the engine abruptly (host death).
    /// After `Shutdown` the engine finishes the graceful stop with no sender left.
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub snapshot: watch::Receiver<HostSnapshot>,
    /// Saved chats and local permission history, read by the engine's history worker off the UI thread. Dropping every sender
    /// ends only that worker.
    pub history: mpsc::UnboundedSender<HistoryRequest>,
    /// Resolves when shutdown has fully finished (also if the engine loop ends for any reason).
    pub done: oneshot::Receiver<()>,
}

#[derive(Debug)]
pub struct Engine;

impl Engine {
    /// Start with the real parts: `PiAdapter::new(&config)`,
    /// `HermesAdapter::new(&config)`, `OllamaManager::new(OllamaConfig::for_host(..))`,
    /// `SyncConfig::from_host_config(&config)`, all on `config.settings`.
    ///
    /// Synchronous setup errors (data dir locked, store cannot open, bad key) are returned here;
    /// everything after that is reported through events and the snapshot. Must be called inside a
    /// tokio runtime (it spawns the engine loop).
    pub fn start(config: HostConfig) -> Result<EngineHandle> {
        let parts = |config: &HostConfig, tools: &ToolServer, _: &Arc<Store>| {
            (Self::real_parts(config, tools), ())
        };
        start_inner(config, parts).map(|(handle, ())| handle)
    }

    /// [`Self::start`], with what a test reads of the engine.
    #[cfg(feature = "test-support")]
    pub fn start_observed(config: HostConfig) -> Result<(EngineHandle, Observed)> {
        observed(config, Self::real_parts)
    }

    /// [`Self::start_observed`], with each real adapter wrapped by `wrap`: for a test that stands
    /// between the engine and a real runtime, such as one that breaks the runtime's hook.
    #[cfg(feature = "test-support")]
    pub fn start_observed_wrapped(
        config: HostConfig,
        wrap: impl Fn(Arc<dyn RuntimeAdapter>) -> Arc<dyn RuntimeAdapter>,
    ) -> Result<(EngineHandle, Observed)> {
        observed(config, |config, tools| {
            let mut parts = Self::real_parts(config, tools);
            parts.adapters = (parts.adapters.into_iter())
                .map(|(kind, adapter)| (kind, wrap(adapter)))
                .collect();
            parts
        })
    }

    #[cfg(feature = "test-support")]
    pub fn start_observed_as(
        config: HostConfig,
        owner: &HostEnvironment,
    ) -> Result<(EngineHandle, Observed)> {
        observed(config, |config, tools| {
            EngineParts::for_owner(config, tools, owner)
        })
    }

    fn real_parts(config: &HostConfig, tools: &ToolServer) -> EngineParts {
        EngineParts::for_owner(config, tools, &HostEnvironment::from_process())
    }

    pub fn start_with(config: HostConfig, parts: EngineParts) -> Result<EngineHandle> {
        start_inner(config, |_, _, _| (parts, ())).map(|(handle, ())| handle)
    }

    /// [`Self::start_with`], with what a test reads of the engine.
    #[cfg(feature = "test-support")]
    pub fn start_with_observed(
        config: HostConfig,
        parts: EngineParts,
    ) -> Result<(EngineHandle, Observed)> {
        observed(config, |_, _| parts)
    }
}

#[cfg(feature = "test-support")]
fn observed(
    config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &ToolServer) -> EngineParts,
) -> Result<(EngineHandle, Observed)> {
    start_inner(config, |config, tools, store| {
        let mut parts = make_parts(config, tools);
        let (projected, inputs) = mpsc::unbounded_channel();
        parts.hooks.projected = Some(projected);
        (parts, Observed::of(store, tools, inputs))
    })
}

fn saved_runtime(store: &Store) -> Result<Option<RuntimeKind>> {
    let key = settings_keys::selected_runtime();
    let Some(word) = store.get_setting(key)? else {
        return Ok(None);
    };
    let kind = RuntimeKind::from_word(&word)
        .with_context(|| format!("the saved setting {key} is {word:?}, which names no runtime"))?;
    Ok(Some(kind))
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

/// Starts the engine on the parts `make_parts` builds, and returns what else it built.
fn start_inner<T>(
    mut config: HostConfig,
    make_parts: impl FnOnce(&HostConfig, &ToolServer, &Arc<Store>) -> (EngineParts, T),
) -> Result<(EngineHandle, T)> {
    let rt = tokio::runtime::Handle::try_current()
        .context("the engine must be started inside a tokio runtime")?;
    // Reject an invalid configuration before creating directories, opening the database,
    // binding listeners or launching anything.
    config.validate()?;
    let layout = data_folder(&mut config)?;
    let lock = layout.lock()?;
    let store = Arc::new(Store::open(&layout.db(), &config.settings.engine().store)?);
    let saved = saved_runtime(&store)?;
    let secret_key = layout.load_or_create_secret_key()?;
    let host_id = host_id_of(&secret_key);
    let (log, log_rx) = LogSink::channel();
    let (tool_server, tool_requests, permission_requests) =
        ToolServer::start(&config.settings, log.clone())
            .context("starting the host tool server")?;
    let (parts, extra) = make_parts(&config, &tool_server, &store);
    for kind in RuntimeKind::ALL {
        if !parts.adapters.contains_key(&kind) {
            bail!("no adapter for {kind}");
        }
    }

    let selected = config
        .runtime
        .or(saved)
        .unwrap_or(config.settings.host().runtime_fallback());

    reconcile_identities(&store, &config, &log)?;
    if let Some(kind) = config.runtime
        && saved != Some(kind)
        && let Err(e) = store.set_setting(settings_keys::selected_runtime(), kind.as_str())
    {
        log.warn(
            Component::Engine,
            format!("could not save the selected runtime: {e:#}"),
        );
    }

    let mut snap = HostSnapshot::new(&host_id, &config.name, &config.data_dir, selected);
    snap.model = crate::api::ModelStatus::for_settings(&config.settings);
    snap.runtime.description = Some(parts.adapters[&selected].describe());
    snap.counts = store.counts().context("counting the saved chats")?;
    snap.cursors = store.cursors().context("reading the sync cursors")?;
    let (snapshot_tx, snapshot_rx) = watch::channel(snap.clone());
    let (commands_tx, commands) = mpsc::unbounded_channel();
    let (events, events_rx) = mpsc::unbounded_channel();
    let (tasks_tx, tasks_rx) = mpsc::unbounded_channel();
    let (done_tx, done_rx) = oneshot::channel();
    let host_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.host_log())
        .with_context(|| format!("opening {}", layout.host_log().display()))?;
    let permissions = approval::open_permissions(&config, &log, parts.clock.now_ms())?;
    // Serves saved chats from now on, while startup below runs.
    let (history_tx, history_rx) = mpsc::unbounded_channel();
    let gate = parts.hooks.history_gate.clone();
    let history = HistoryWorker::start(store.clone(), &permissions, gate, history_rx, log.clone());
    let scheduler = Scheduler::new(&config.settings.engine().scheduler, &parts.clock);
    let mut tasks = JoinSet::new();
    let (rank_tx, host_rank) = watch::channel(parts.hooks.host_rank.map(|rank| HostRankSample {
        rank,
        ..Default::default()
    }));
    if parts.hooks.host_rank.is_none() {
        tasks.spawn(host_rank::monitor(
            config.settings.engine().host_rank.clone(),
            rank_tx,
        ));
    }
    let peers = PeerBook::new(store.clone(), host_id.clone(), &config);
    let core = Core {
        host_rank,
        host_id,
        config,
        store_feed: store.subscribe(),
        store: store.clone(),
        adapters: parts.adapters,
        model: parts.model,
        peers,
        hooks: parts.hooks,
        clock: parts.clock,
        lock: Some(lock),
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
        switch: None,
        restart_failures: 0,
        closing: None,
        commands_closed: false,
        refresh_at: None,
        store_changed: false,
        context_warned: None,
        scheduler,
        tool_server,
        tool_requests,
        permission_requests,
        approvals: approval::Services::new(permissions, parts.intent, parts.pages),
        launched: None,
        history,
    };
    rt.spawn(core.run(secret_key, parts.sync, parts.classifier, done_tx));

    let handle = EngineHandle {
        commands: commands_tx,
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    Ok((handle, extra))
}

enum TaskMsg {
    Progress {
        op: u64,
        step: String,
    },
    Prepared {
        op: u64,
    },
    Started {
        op: u64,
        result: Result<StartedRuntime>,
    },
    SwitchPrepared {
        op: u64,
        result: Result<()>,
    },
    Session {
        op: u64,
        result: std::result::Result<SessionReady, turn::OpenFailed>,
    },
    /// The owner's message in the turn `generation` and what it asked for. Errors provide no
    /// coverage.
    Intent {
        generation: u64,
        conn_id: Option<u64>,
        /// An error is a failure's reason code only.
        result: Result<(String, intent::Candidates), String>,
    },
    /// What the local model named a site's subject. An error is a failure's reason code only.
    PageSubject {
        site: String,
        result: Result<String, String>,
    },
    /// The classifier loaded (with a line for the log) or why it could not.
    ClassifierStarted {
        result: Result<(Arc<dyn classifier::Score>, String), String>,
    },
    /// The classifier's answer about operation `operation` of turn `generation`. An error is
    /// the reason there is none, for the log only.
    Classified {
        generation: u64,
        operation: String,
        result: Result<policy::Prediction, String>,
    },
    /// What the look `key` of a check of turn `generation` found on disk: `None` when it did not
    /// end within `tools.observe_wait`.
    Observed {
        generation: u64,
        key: String,
        observed: Option<facts::Observation>,
    },
    /// The target of operation `operation` of turn `generation` was read again before its
    /// commit: `unchanged` when it is as the decision saw it.
    Reobserved {
        generation: u64,
        operation: String,
        unchanged: bool,
    },
    /// The stop `op` ([`Core::stop`]) ended.
    Stopped {
        op: u64,
        /// `None` when how the connection ended is unknown.
        stopped: Option<crate::acp::Stopped>,
        left: LeftRunning,
        /// Why stopping the runtime failed.
        cleanup: Option<String>,
    },
}

enum Input {
    /// `None`: every command sender is gone.
    Command(Option<Command>),
    Task(TaskMsg),
    Tool(ToolRequest),
    Permission(HookRequest),
    CheckLeft,
    /// From the active turn's stream (`None` if it closed without `Done`).
    Turn(Option<TurnEvent>),
    ConnClosed {
        conn_id: u64,
        reason: String,
    },
    StoreChanged,
    Log(LogLine),
    /// `false`: the watch's sender is gone.
    Peers(bool),
    Model(bool),
    Timer,
}

enum Exit {
    Shutdown,
    Abort(&'static str),
}

pub(crate) struct Core {
    // Fixed for the engine's life.
    host_id: String,
    config: HostConfig,
    store: Arc<Store>,
    adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
    model: Arc<dyn ModelManager>,
    peers: PeerBook,
    hooks: EngineHooks,
    clock: Clock,
    lock: Option<HostLock>,
    log: LogSink,

    commands: mpsc::UnboundedReceiver<Command>,
    tasks_tx: mpsc::UnboundedSender<TaskMsg>,
    tasks_rx: mpsc::UnboundedReceiver<TaskMsg>,
    store_feed: broadcast::Receiver<Record>,
    log_rx: mpsc::UnboundedReceiver<LogLine>,
    peers_rx: Option<watch::Receiver<Vec<crate::api::PeerStatus>>>,
    /// `None` until the model manager is started.
    model_rx: Option<watch::Receiver<crate::api::ModelStatus>>,

    events: mpsc::UnboundedSender<Event>,
    snapshot_tx: watch::Sender<HostSnapshot>,
    /// Working copy; derived fields are recomputed by [`Core::publish`].
    snap: HostSnapshot,
    host_log: File,
    /// Writing `host_log` failed and the owner was told; cleared by the next line written.
    host_log_failed: bool,

    sync: Option<SyncService>,
    /// Spawned work; dropping the set aborts it.
    tasks: JoinSet<()>,
    last_op: u64,
    /// Saved selection (changes only in a switch's Commit step).
    selected: RuntimeKind,
    /// The runtime `runtime` refers to: the selected one, or the switch target while a switch
    /// starts it.
    kind: RuntimeKind,
    runtime: Runtime,
    turn: Option<Turn>,
    switch: Option<Switch>,
    restart_failures: usize,
    /// `Shutdown` received; deadline for the active turn to finish.
    closing: Option<Instant>,
    /// Every sender was dropped after `Shutdown`: nothing more can arrive.
    commands_closed: bool,
    refresh_at: Option<Instant>,
    store_changed: bool,
    /// Context length the warning of a short one was last logged for.
    context_warned: Option<u64>,
    host_rank: watch::Receiver<Option<HostRankSample>>,
    scheduler: Scheduler,
    tool_server: ToolServer,
    tool_requests: mpsc::Receiver<ToolRequest>,
    permission_requests: PermissionReceiver,
    approvals: approval::Services,
    /// The hook of the launch that is running or starting.
    launched: Option<hooks::Launched>,
    /// Answers `HistoryRequest`s; stopped and joined before the lock is released.
    history: HistoryWorker,
}

impl Core {
    async fn run(
        mut self,
        key: SecretKey,
        sync: SyncConfig,
        classifier: ClassifierSource,
        done: oneshot::Sender<()>,
    ) {
        self.startup(key, sync, classifier).await;
        let exit = loop {
            self.reap_tasks();
            self.publish();
            let input = self.next_input().await;
            // A question whose deadline passed is retired before any input can answer it.
            self.expire_approvals();
            if let Some(exit) = self.handle(input) {
                break exit;
            }
            self.continue_switch();
            if self.closing.is_some() && self.turn.is_none() {
                break Exit::Shutdown;
            }
        };
        self.history.signal_stop();
        match exit {
            Exit::Shutdown => self.shutdown().await,
            Exit::Abort(why) => self.abort(why).await,
        }
        let _ = done.send(());
    }

    async fn startup(&mut self, key: SecretKey, sync: SyncConfig, classifier: ClassifierSource) {
        let dir = self.config.data_dir.display().to_string();
        self.log.info(
            Component::Engine,
            format!(
                "starting host {} ({}) in {dir}; runtime {}",
                self.config.name,
                short_id(&self.host_id),
                self.selected
            ),
        );

        match SyncService::start(key, self.store.clone(), sync, self.log.clone()).await {
            Ok(sync) => {
                self.peers.open(&sync, &self.log);
                let addrs = sync.bound_addrs();
                if !addrs.is_empty() {
                    let mut text = String::new();
                    for a in &addrs {
                        let _ = writeln!(text, "{a}");
                    }
                    let path = self.config.layout().sync_addr();
                    if let Err(e) = std::fs::write(&path, text) {
                        self.log.warn(
                            Component::Engine,
                            format!("writing {}: {e}", path.display()),
                        );
                    }
                }
                let mut peers = sync.peers();
                self.snap.peers.clone_from(&peers.borrow_and_update());
                self.peers_rx = Some(peers);
                self.sync = Some(sync);
            }
            Err(e) => self
                .log
                .error(Component::Engine, format!("sync could not start: {e:#}")),
        }

        for kind in RuntimeKind::ALL {
            let adapter = self.adapter(kind);
            match AssertUnwindSafe(adapter.cleanup(self.log.clone()))
                .catch_unwind()
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => self.log.warn(
                    Component::Engine,
                    format!("cleaning up {kind} leftovers: {e:#}"),
                ),
                Err(panic) => self.log.error(
                    Component::Engine,
                    format!(
                        "cleaning up {kind} panicked: {}",
                        panic_message(panic.as_ref())
                    ),
                ),
            }
        }

        self.refresh_grants();
        self.start_classifier(&classifier);

        // Ollama is given the runtime's context when it starts and EVY never stops it, so settings
        // the runtime refuses must not reach it. The launch below fails on them and says why.
        if self.adapter(self.selected).check_settings().is_ok() {
            self.start_model();
        }

        self.launch(self.selected, StartReason::Initial, true);
        self.recover_schedules();
    }

    /// Starts the model manager, once: for the first runtime that accepts its settings.
    fn start_model(&mut self) {
        if self.model_rx.is_some() {
            return;
        }
        self.model.start(self.log.clone());
        let mut model = self.model.status();
        self.snap.model = model.borrow_and_update().clone();
        self.model_rx = Some(model);
        self.check_model_context();
    }

    async fn next_input(&mut self) -> Input {
        let conn = self.conn().cloned();
        let deadline = self.next_deadline();
        let (stream, waiting) = match self.turn.as_mut() {
            Some(turn) => turn.watch(),
            None => (None, Vec::new()),
        };
        tokio::select! {
            biased;
            cmd = self.commands.recv(), if !self.commands_closed => Input::Command(cmd),
            Some(msg) = self.tasks_rx.recv() => Input::Task(msg),
            event = recv_turn(stream) => Input::Turn(event),
            () = check_left(waiting) => Input::CheckLeft,
            Some(request) = self.tool_requests.recv() => Input::Tool(request),
            Some(request) = self.permission_requests.recv() => Input::Permission(request),
            (conn_id, reason) = conn_closed(conn) => Input::ConnClosed { conn_id, reason },
            _ = self.store_feed.recv() => Input::StoreChanged,
            Some(line) = self.log_rx.recv() => Input::Log(line),
            ok = watch_changed(self.peers_rx.as_mut()) => Input::Peers(ok),
            ok = watch_changed(self.model_rx.as_mut()) => Input::Model(ok),
            () = self.clock.wait(deadline) => Input::Timer,
        }
    }

    fn handle(&mut self, input: Input) -> Option<Exit> {
        match input {
            Input::Command(None) if self.closing.is_some() => self.commands_closed = true,
            Input::Command(None) => return Some(Exit::Abort("every command sender was dropped")),
            Input::Command(Some(cmd)) => self.on_command(cmd),
            Input::Task(msg) => self.on_task(msg),
            Input::Turn(event) => return self.on_turn_event(event),
            Input::Tool(request) => self.on_tool_request(request),
            Input::Permission(request) => self.on_permission(request),
            Input::CheckLeft => self.on_check_left(),
            Input::ConnClosed { conn_id, reason } => self.on_conn_closed(conn_id, &reason),
            Input::StoreChanged => {
                self.store_changed = true;
                self.schedule_refresh();
            }
            Input::Log(line) => self.on_log(line),
            Input::Peers(ok) => {
                if !ok {
                    self.peers_rx = None;
                }
                self.schedule_refresh();
            }
            Input::Model(ok) => match &mut self.model_rx {
                Some(rx) if ok => {
                    self.snap.model = rx.borrow_and_update().clone();
                    self.check_model_context();
                }
                _ => self.model_rx = None,
            },
            Input::Timer => return self.on_timer(),
        }
        None
    }

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            Command::SendPrompt {
                conversation_id,
                text,
            } => self.admit_prompt(conversation_id, text, None),
            Command::CancelTurn => self.cancel_turn(),
            Command::SwitchRuntime(to) => self.request_switch(to),
            Command::RestartRuntime => self.restart_runtime(),
            Command::AddPeer(id) => self.add_peer(&id),
            Command::RemovePeer(id) => self.remove_peer(&id),
            Command::ResolveMissed { version, run } => self.resolve_missed(&version, run),
            Command::ResolvePermission { request, decision } => {
                self.resolve_permission(&request, decision);
            }
            Command::RevokeGrant { grant } => self.revoke_grant(grant),
            Command::Shutdown => {
                if self.closing.is_none() {
                    self.log.info(Component::Engine, "shutdown requested");
                    self.closing =
                        Some(self.clock.now() + self.config.settings.engine().shutdown_turn_wait);
                    self.cancel_turn();
                }
            }
        }
    }

    fn on_task(&mut self, msg: TaskMsg) {
        match msg {
            TaskMsg::Progress { op, step } => self.on_progress(op, step),
            TaskMsg::Prepared { op } => self.on_prepared(op),
            TaskMsg::Started { op, result } => self.on_started(op, result),
            TaskMsg::SwitchPrepared { op, result } => self.on_switch_prepared(op, result),
            TaskMsg::Session { op, result } => self.on_session(op, result),
            TaskMsg::Intent {
                generation,
                conn_id,
                result,
            } => self.on_intent(generation, conn_id, result),
            TaskMsg::PageSubject { site, result } => self.on_page_subject(&site, result),
            TaskMsg::ClassifierStarted { result } => self.on_classifier_started(result),
            TaskMsg::Classified {
                generation,
                operation,
                result,
            } => self.on_classified(generation, &operation, result),
            TaskMsg::Observed {
                generation,
                key,
                observed,
            } => self.on_observed(generation, &key, observed),
            TaskMsg::Reobserved {
                generation,
                operation,
                unchanged,
            } => self.on_reobserved(generation, &operation, unchanged),
            TaskMsg::Stopped {
                op,
                stopped,
                left,
                cleanup,
            } => self.on_stopped(op, stopped, &left, cleanup),
        }
    }

    /// Why no turn can start now, in words for the owner.
    fn admission_error(&self) -> Option<String> {
        if self.closing.is_some() {
            return Some("EVY is closing.".to_owned());
        }
        if let Some(s) = &self.switch
            && s.admission_closed()
        {
            return Some(format!(
                "EVY is switching to {}. Try again in a moment.",
                s.to
            ));
        }
        if self.turn.is_some() {
            return Some("EVY is still answering. Wait for the reply or stop it first.".to_owned());
        }
        match &self.runtime {
            Runtime::Running(_) => None,
            Runtime::Failed { error } => Some(format!("EVY can't answer right now: {error}")),
            Runtime::Stopping {
                then: AfterStop::Fail { why },
                ..
            } => Some(format!(
                "EVY can't answer right now: {}",
                self.stopped_text(why, &TEXT.runtime_stops.stopping)
            )),
            _ => Some("EVY is getting ready. Try again in a moment.".to_owned()),
        }
    }

    fn on_timer(&mut self) -> Option<Exit> {
        self.expire_approvals();
        self.expire_attach();
        let now = self.clock.now();
        if !self.snap.grants.is_empty() {
            let now_ms = self.clock.now_ms();
            self.snap
                .grants
                .retain(|grant| grant.expires_at_ms > now_ms);
        }
        if self.scheduler.tick_at <= now
            && let Some(due) = self.tick_scheduler()
        {
            self.admit_prompt(Some(due.conversation_id), due.prompt, Some(due.turn));
        }
        if self.refresh_at.is_some_and(|at| at <= now) {
            self.refresh_at = None;
            self.refresh();
        }
        self.end_backoff(now);
        if let Some(deadline) = self.closing
            && deadline <= now
            && self.turn.is_some()
        {
            self.log.warn(
                Component::Engine,
                "the active turn did not stop in time; shutting down anyway",
            );
            return Some(Exit::Shutdown);
        }
        None
    }

    fn next_deadline(&self) -> Option<Instant> {
        let backoff = match self.runtime {
            Runtime::Backoff { until } => Some(until),
            _ => None,
        };
        let closing = self.closing.filter(|_| self.turn.is_some());
        let question = self.turn.as_ref().and_then(|t| t.approvals.deadline());
        [
            self.attach_deadline(),
            self.refresh_at,
            backoff,
            closing,
            question,
            Some(self.scheduler.tick_at),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn reap_tasks(&mut self) {
        while let Some(joined) = self.tasks.try_join_next() {
            if let Err(e) = joined
                && e.is_panic()
            {
                self.log.error(
                    Component::Engine,
                    format!("a background task panicked: {e}"),
                );
            }
        }
    }

    fn adapter(&self, kind: RuntimeKind) -> Arc<dyn RuntimeAdapter> {
        self.adapters[&kind].clone()
    }

    fn next_op(&mut self) -> u64 {
        self.last_op += 1;
        self.last_op
    }

    /// Spawn `work` and send its message to the loop; if it panics, send `on_panic(message)`
    /// instead, so the loop never waits forever for an answer.
    fn spawn_task(
        &mut self,
        work: impl Future<Output = TaskMsg> + Send + 'static,
        on_panic: impl FnOnce(String) -> TaskMsg + Send + 'static,
    ) -> tokio::task::AbortHandle {
        let tx = self.tasks_tx.clone();
        self.tasks.spawn(async move {
            let msg = match AssertUnwindSafe(work).catch_unwind().await {
                Ok(msg) => msg,
                Err(panic) => on_panic(panic_message(panic.as_ref())),
            };
            let _ = tx.send(msg);
        })
    }

    /// `read` files off the loop, within `tools.observe_wait`, and send the loop `message` of
    /// what it found: `None` when it did not end in that time or panicked.
    fn spawn_read<T: Send + 'static>(
        &mut self,
        read: impl FnOnce() -> T + Send + 'static,
        message: impl FnOnce(Option<T>) -> TaskMsg + Clone + Send + 'static,
    ) -> tokio::task::AbortHandle {
        let wait = self.config.settings.tools().observe_wait;
        let log = self.log.clone();
        let failed = message.clone();
        self.spawn_task(
            async move { message(facts::within(wait, read).await) },
            move |panic| {
                log.error(
                    Component::Engine,
                    format!("reading a file panicked: {panic}"),
                );
                failed(None)
            },
        )
    }

    fn publish(&mut self) {
        self.snap.host_rank = *self.host_rank.borrow();
        self.snap.selected_runtime = self.selected;
        self.snap.runtime.kind = self.kind;
        self.snap.runtime.state = self.runtime_state();
        self.snap.active_turn = self.turn.as_ref().map(|t| ActiveTurn {
            conversation_id: t.conversation_id.clone(),
            runtime: t.runtime,
            user_text: t.user_text.clone(),
            started_at_ms: t.started_at_ms,
            cancelling: t.cancelling,
            scheduled: t.scheduled.is_some(),
        });
        self.snap.pending_approvals = self.turn.as_ref().map_or_default(|t| t.approvals.views());
        if let Some(s) = &self.switch {
            self.snap.switch = Some(s.status());
        }
        let snap = &self.snap;
        self.snapshot_tx.send_if_modified(|current| {
            if current == snap {
                false
            } else {
                *current = snap.clone();
                true
            }
        });
    }

    fn schedule_refresh(&mut self) {
        if self.refresh_at.is_none() {
            self.refresh_at =
                Some(self.clock.now() + self.config.settings.engine().refresh_interval);
        }
    }

    fn refresh(&mut self) {
        if std::mem::take(&mut self.store_changed) {
            self.emit(Event::StoreChanged);
        }
        // The last values stay shown when the store cannot be read.
        match self.store.counts() {
            Ok(counts) => self.snap.counts = counts,
            Err(e) => (self.log).warn(
                Component::Engine,
                format!("counting the saved chats: {e:#}"),
            ),
        }
        match self.store.cursors() {
            Ok(cursors) => self.snap.cursors = cursors,
            Err(e) => (self.log).warn(
                Component::Engine,
                format!("reading the sync cursors: {e:#}"),
            ),
        }
        if let Some(rx) = &mut self.peers_rx {
            self.snap.peers.clone_from(&rx.borrow_and_update());
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn on_log(&mut self, line: LogLine) {
        let written = writeln!(self.host_log, "{line}");
        self.emit(Event::Log(line));
        match written {
            Ok(()) => self.host_log_failed = false,
            // Told once per run of failures, as an event only: the log is what cannot be written.
            Err(e) => {
                if !std::mem::replace(&mut self.host_log_failed, true) {
                    let path = self.config.layout().host_log();
                    self.emit(Event::Log(LogLine::new(
                        crate::log::LogLevel::Error,
                        Component::Engine,
                        format!("writing {}: {e}", path.display()),
                    )));
                }
            }
        }
    }

    fn drain_logs(&mut self) {
        while let Ok(line) = self.log_rx.try_recv() {
            self.on_log(line);
        }
    }

    fn check_model_context(&mut self) {
        let expected = self.adapter(self.selected).context_window();
        if let Some(len) = self.snap.model.context_length
            && len < expected
            && self.context_warned != Some(len)
        {
            self.context_warned = Some(len);
            self.log.warn(
                Component::Engine,
                format!(
                    "the model serves a {len}-token context but {} expects {expected}; \
                     long chats may be cut short",
                    self.selected.display_name()
                ),
            );
        }
    }

    fn add_peer(&mut self, id: &str) {
        let id = id.trim();
        match self.peers.add(id, self.sync.as_ref()) {
            Ok(()) => self
                .log
                .info(Component::Engine, format!("peer {} added", short_id(id))),
            Err(e) => self
                .log
                .warn(Component::Engine, format!("peer not added: {e:#}")),
        }
        self.schedule_refresh();
    }

    fn remove_peer(&mut self, id: &str) {
        let id = id.trim();
        match self.peers.remove(id, self.sync.as_ref()) {
            Ok(()) => self
                .log
                .info(Component::Engine, format!("peer {} removed", short_id(id))),
            Err(e) => self
                .log
                .warn(Component::Engine, format!("peer not removed: {e:#}")),
        }
        self.schedule_refresh();
    }

    /// Graceful: the active turn has finished or was given up on.
    async fn shutdown(&mut self) {
        if let Some(turn) = self.retire_turn() {
            self.emit(Event::TurnFailed {
                conversation_id: turn.conversation_id,
                error: "EVY closed before finishing this reply.".to_owned(),
                cancelled: true,
            });
        }
        // Abort in-flight work (a launch task drops its connection, which kills the child).
        self.tasks.shutdown().await;
        self.switch = None;
        if let Some(conn) = self.take_conn() {
            conn.shutdown(self.config.settings.engine().stop_grace)
                .await;
        }
        // Both, not only the current one: a switch in flight, or a rollback whose stop failed, can
        // leave the other runtime running. Stopping one that never ran is quick and quiet.
        for kind in [self.kind, self.kind.other()] {
            if let Err(e) = self.adapter(kind).stop().await {
                self.log
                    .warn(Component::Engine, format!("stopping {kind}: {e:#}"));
            }
        }
        self.model.shutdown().await;
        if let Some(sync) = self.sync.take() {
            sync.shutdown().await;
        }
        self.runtime = Runtime::Stopped;
        self.history.join().await;
        self.lock.take();
        self.log.info(Component::Engine, "stopped");
        self.drain_logs();
        self.publish();
    }

    /// Host death: drop everything at once (children are killed, nothing more is committed). A
    /// history read already running is still awaited: the lock must outlive it.
    async fn abort(&mut self, why: &str) {
        self.log
            .warn(Component::Engine, format!("stopping abruptly: {why}"));
        self.tasks.abort_all();
        self.turn = None;
        self.runtime = Runtime::Stopped;
        self.switch = None;
        self.sync.take();
        self.history.join().await;
        self.lock.take();
        self.drain_logs();
        self.publish();
    }
}

async fn recv_turn(stream: Option<&mut mpsc::UnboundedReceiver<TurnEvent>>) -> Option<TurnEvent> {
    match stream {
        Some(stream) => stream.recv().await,
        None => std::future::pending().await,
    }
}

async fn check_left(waiting: Vec<&mut oneshot::Sender<tools_permissions::CheckReply>>) {
    if waiting.is_empty() {
        return std::future::pending().await;
    }
    futures::future::select_all(waiting.into_iter().map(|reply| Box::pin(reply.closed()))).await;
}

async fn conn_closed(conn: Option<Arc<AcpConnection>>) -> (u64, String) {
    match conn {
        Some(conn) => (conn.id(), conn.closed().await),
        None => std::future::pending().await,
    }
}

async fn watch_changed<T>(rx: Option<&mut watch::Receiver<T>>) -> bool {
    match rx {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

fn hook_set(flag: &AtomicBool) -> bool {
    flag.load(Ordering::SeqCst)
}

/// Creates the data folder and its folders, and names it in `config` by its real path from then
/// on. Runtime launches, hook files and installs need absolute paths, and the snapshot should
/// show where the data really is. A link above it (on macOS `/tmp` is one) would otherwise give
/// each workspace two names: the one EVY decides on, and the real one the runtimes work in and
/// every open file reports, which EVY would then take for outside it.
/// The folder may not exist before this, so it is created first.
fn data_folder(config: &mut HostConfig) -> Result<crate::config::DataLayout> {
    config.data_dir = std::path::absolute(&config.data_dir)
        .with_context(|| format!("resolving {}", config.data_dir.display()))?;
    config.layout().create_dirs()?;
    config.data_dir = std::fs::canonicalize(&config.data_dir)
        .with_context(|| format!("resolving {}", config.data_dir.display()))?;
    Ok(config.layout())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::hermes::HermesAdapter;
    use crate::runtime::pi::PiAdapter;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap()
    }

    #[test]
    fn a_data_folder_under_a_link_is_named_by_its_real_path() {
        let names = &fixture()["linked_data_dir"];
        let name = |key: &str| names[key].as_str().unwrap().to_owned();
        let tmp = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(tmp.path()).unwrap();
        let real = top.join(name("real"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, top.join(name("link"))).unwrap();
        let named = top.join(name("link")).join(name("data_dir"));
        let mut config = HostConfig::new(
            "linked",
            &named,
            crate::runtime_names::BrowserTarget::idle(&named),
        );

        let layout = data_folder(&mut config).unwrap();
        let data = real.join(name("data_dir"));
        assert_eq!(config.data_dir, data);
        assert_eq!(layout, config.layout());
        for workspace in [layout.pi_workspace(), layout.hermes_workspace()] {
            assert!(workspace.starts_with(&data), "{}", workspace.display());
            assert_eq!(std::fs::canonicalize(&workspace).unwrap(), workspace);
        }
        let pi = PiAdapter::new(&config).describe();
        let hermes = HermesAdapter::new(&config).describe();
        assert_eq!(pi.session_cwd, layout.pi_workspace().display().to_string());
        assert_eq!(
            hermes.session_cwd,
            layout.hermes_workspace().display().to_string()
        );
    }
}
