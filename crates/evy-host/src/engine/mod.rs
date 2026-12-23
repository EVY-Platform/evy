//! The engine: one `select!` loop that owns all host state.
//!
//! - **Startup:** take the lock → open the store → load or create the secret key → start sync →
//!   `cleanup()` both adapters → start the model manager → `prepare` + `start` the saved runtime
//!   (`settings.selected_runtime`, overridden by `HostConfig::runtime`, else the configured
//!   fallback). Sending is refused until the runtime is `Ready`. The configuration is validated
//!   before anything is created, and a model identity change marks each runtime's cached
//!   sessions dirty before any can be reused.
//! - **One turn at a time per host.** A prompt sent while `Busy` is rejected with `TurnFailed`.
//! - **One loop owns all state** (`Core`): commands, the active turn's stream, the current
//!   connection's `closed()`, store commits (→ `Event::StoreChanged`), sync/model status, log lines
//!   and timers. Long work (prepare, start, stop, import, load) runs in spawned tasks that report
//!   back as `TaskMsg`s tagged with an operation id, so `CancelTurn` is always handled promptly
//!   and a late answer for an abandoned operation is recognised and dropped.
//! - **Supervision:** if the *current* connection exits unasked (`closed()` is only watched for the
//!   connection in `Runtime::Running`; a planned stop moves it out of that state first), fail any
//!   active turn, restart with backoff 1, 2, 4, 8, 16 s (5 attempts), then `Failed`.
//!   `RestartRuntime` resets the counter.
//! - **Switch** (`switch.rs`): Prepare → Drain → Start → Commit, with rollback.
//! - **Turn** (`turn.rs`): ensure-session (new / none / load / import per the `seen_hash` table),
//!   mark dirty, prompt, `Store::commit_turn`, then `TurnFinished`.
//! - **Logs:** every `LogLine` goes to `logs/host.log` and `Event::Log`.
//! - **Snapshot:** recomputed after every input and published only when it changed. Store counts,
//!   cursors, peers and `Event::StoreChanged` are refreshed at most every [`EngineSettings::refresh_interval`], so a
//!   sync backlog of thousands of records does not rebuild the snapshot per record.
//! - **Sync:** writes `SyncService::bound_addrs` to `<data-dir>/sync.addr`; `AddPeer`/`RemovePeer`
//!   go through the peer book (`peers.rs`), the one owner of the saved list and the allowlist.
//! - **Model:** mirrors `ModelManager::status` into the snapshot; logs a warning when the served
//!   context is below the configured context while Hermes is selected.
//! - **History** (`history.rs`): a separate worker answers the UI's `HistoryRequest`s from the
//!   same store, so opening a chat never waits on this loop and the loop never waits on a read.
//!   It starts before startup and stops with the loop.
//! - **Shutdown:** cancel the active turn and wait up to 5 s → shut down the ACP connection →
//!   `stop()` both adapters, the current one first (a rollback whose stop failed can leave the
//!   other running) → close sync → stop the history worker (a read in progress finishes; queued
//!   requests are refused) → release the lock → resolve `done`. Ollama keeps running.
//! - **Host death:** dropping every `commands` sender before `Shutdown` stops the engine
//!   abruptly, as if the process died: in-flight work is aborted, the ACP child is killed, nothing
//!   more is committed, the history worker stops as on shutdown, the lock is released and `done`
//!   resolves. After `Shutdown` the graceful stop carries on with no sender left.

mod approval;
mod classifier;
mod clock;
pub(crate) mod facts;
pub(crate) mod grants;
mod history;
mod hooks;
pub(crate) mod intent;
pub(crate) mod operations;
mod peers;
pub(crate) mod policy;
#[cfg(feature = "test-support")]
mod records;
mod scheduler;
mod switch;
mod turn;

/// Where `scripts/fetch-classifier.sh` puts the native library, for tests.
#[cfg(feature = "test-support")]
pub use classifier::fetched_library_dir;
/// The live tests' check of the classifier inputs they capture (`tests/support/permission_capture.rs`).
#[cfg(feature = "test-support")]
pub use classifier::projection::capture as permission_capture;
pub use classifier::reference as permission_reference;
pub use clock::Clock;
#[cfg(feature = "test-support")]
pub use clock::ClockHand;
pub use history::Gate;
#[cfg(feature = "test-support")]
pub use records::{AuditRecord, PermissionRecords};

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::FutureExt as _;
use iroh::SecretKey;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::acp::{AcpConnection, TurnEvent};
use crate::api::{
    ActiveTurn, Command, Event, HistoryRequest, HostSnapshot, LogLine, LogSink, RuntimeState,
};
use crate::config::{
    Component, EngineSettings, HostConfig, HostLock, host_id as host_id_of, short_id,
};
use crate::host_rank::{self, HostRank, HostRankSample};
use crate::model::{ModelManager, OllamaConfig, OllamaManager};
use crate::record::Record;
use crate::runtime::install::HostEnvironment;
#[cfg(feature = "test-support")]
use crate::runtime::native_tools::HookEndpoint;
use crate::runtime::{
    HermesAdapter, LeftRunning, PiAdapter, ProgressSink, RuntimeAdapter, RuntimeKind,
    StartedRuntime, profiles,
};
use crate::store::{Store, settings_keys};
use crate::sync::{SyncConfig, SyncService};
use crate::tools::permissions::{self as tools_permissions, HookRequest, PermissionReceiver};
use crate::tools::{ToolRequest, ToolServer};

/// The embedded resources of the engine's private modules, for `contracts::force_all`.
#[cfg(test)]
pub(crate) fn force_contracts() {
    approval::force_contracts();
    classifier::force_contracts();
}

use grants::PermissionStore;
use history::HistoryWorker;
use intent::{IntentExtractor, PageNamer};
use peers::PeerBook;
use scheduler::Scheduler;
use switch::Switch;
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

#[expect(
    missing_debug_implementations,
    reason = "a bag of injected trait objects"
)]
pub struct EngineParts {
    /// One adapter per runtime kind (both kinds are required).
    pub adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
    /// Real Ollama (`OllamaManager`) or `NoopModelManager`.
    pub model: Arc<dyn ModelManager>,
    pub sync: SyncConfig,
    #[cfg(feature = "test-support")]
    pub hooks: EngineHooks,
    #[cfg(not(feature = "test-support"))]
    hooks: EngineHooks,
    /// The system's, unless a test moves time itself.
    pub clock: Clock,
    intent: Arc<dyn IntentExtractor>,
    /// Names what a web page is about, once per site.
    pages: Arc<dyn PageNamer>,
    classifier: ClassifierSource,
}

enum ClassifierSource {
    /// No classifier was given: steps are decided without one.
    Absent,
    /// The packaged bundle and the pinned native library, loaded off the loop at startup.
    Packaged,
    Ready(Arc<dyn classifier::Score>),
}

impl EngineParts {
    pub fn new(
        adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
        model: Arc<dyn ModelManager>,
        sync: SyncConfig,
    ) -> Self {
        EngineParts {
            adapters,
            model,
            sync,
            hooks: EngineHooks::default(),
            clock: Clock::system(),
            intent: Arc::new(intent::Unavailable),
            pages: Arc::new(intent::Unavailable),
            classifier: ClassifierSource::Absent,
        }
    }

    /// Load the packaged classifier at startup, as [`Engine::start`] does. The library comes
    /// from `HostConfig::classifier_library`, else the data directory.
    #[must_use]
    pub fn with_packaged_classifier(mut self) -> Self {
        self.classifier = ClassifierSource::Packaged;
        self
    }

    /// Answer the classifier from a script instead of the native models, for tests: an
    /// operation's projected inputs in, the prediction's JSON out (`None`: scoring fails, so the
    /// table's answer stands).
    #[must_use]
    pub fn with_classifier_script(mut self, script: ClassifierScript) -> Self {
        self.classifier = ClassifierSource::Ready(Arc::new(approval::ScriptedClassifier(script)));
        self
    }

    pub(crate) fn with_page_namer(mut self, pages: Arc<dyn PageNamer>) -> Self {
        self.pages = pages;
        self
    }

    /// Answer what each web page is about from a script instead of a model, for tests: the
    /// page's address (without query or fragment) and title in, a subject word out (`None`: the
    /// naming fails, so the page is not established).
    #[must_use]
    pub fn with_page_script(self, script: PageScript) -> Self {
        self.with_page_namer(Arc::new(approval::ScriptedPages(script)))
    }

    fn with_local_model(self, local: Arc<intent::ollama::OllamaExtractor>) -> Self {
        self.with_intent(local.clone()).with_page_namer(local)
    }

    pub(crate) fn with_intent(mut self, intent: Arc<dyn IntentExtractor>) -> Self {
        self.intent = intent;
        self
    }

    /// Answer intent extraction from a script instead of a model, for tests: the owner's text
    /// in, the extractor's JSON out (`None`: extraction fails, so nothing is covered).
    #[must_use]
    pub fn with_intent_script(self, script: IntentScript) -> Self {
        self.with_intent(Arc::new(approval::Scripted(script)))
    }
}

/// Owner text in, the intent extractor's JSON out (`None`: the extraction fails).
pub type IntentScript =
    Arc<dyn Fn(&str) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// An operation's projected classifier inputs in, a prediction's JSON out (`None`: scoring
/// fails).
pub type ClassifierScript =
    Arc<dyn Fn(Vec<String>) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// A page's address and title in, a subject word out (`None`: the naming fails).
pub type PageScript = Arc<
    dyn Fn(&str, Option<&str>) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync,
>;

/// Test-only knobs. The defaults change nothing.
#[derive(Clone, Debug, Default)]
pub struct EngineHooks {
    /// Supply a fixed rank instead of sampling the machine running the test.
    pub host_rank: Option<HostRank>,
    /// While true, a turn whose reply finished (`end_turn`) is **not** committed: the engine stops
    /// abruptly instead, exactly as on host death between the runtime finishing and the commit.
    pub die_before_commit: Arc<AtomicBool>,
    /// Supervised restart delays instead of [`EngineSettings::restart_backoff`] (the attempt count is the length).
    pub restart_backoff: Option<Vec<Duration>>,
    /// Each history read first waits for one message on this gate (or for its sender to be
    /// dropped), so a test can hold a read open.
    pub history_gate: Option<Gate>,
    /// Receives the classifier inputs of every operation a hook asks about, whether or not
    /// the classifier is running. An observed start sets it, replacing any other.
    pub projected: Option<mpsc::UnboundedSender<Projected>>,
}

/// The classifier inputs the engine projected for one operation: contract words only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Projected {
    pub operation: String,
    pub runtime: RuntimeKind,
    pub tool: String,
    pub features: Vec<String>,
}

/// What a test reads of a started engine besides its handle
/// ([`Engine::start_observed`], [`Engine::start_with_observed`]).
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct Observed {
    /// The engine's own store: reads see its state and writes reach its commit feed.
    pub store: Arc<Store>,
    /// The tool server's loopback URL and each runtime's `Authorization` header, to call tools
    /// the way a runtime does.
    pub tool_endpoints: HashMap<RuntimeKind, (String, String)>,
    /// The private permission route of the launch that runs now, to call it the way that
    /// launch's hook does.
    pub hook: HookWatch,
    projected: mpsc::UnboundedReceiver<Projected>,
}

#[cfg(feature = "test-support")]
impl Observed {
    /// The classifier inputs of the next operation a hook asks about (`None`: the engine is
    /// gone).
    pub async fn next_projected(&mut self) -> Option<Projected> {
        self.projected.recv().await
    }

    /// The classifier inputs of every operation a hook asked about since the last call.
    pub fn take_projected(&mut self) -> Vec<Projected> {
        std::iter::from_fn(|| self.projected.try_recv().ok()).collect()
    }

    fn of(
        store: &Arc<Store>,
        tools: &ToolServer,
        projected: mpsc::UnboundedReceiver<Projected>,
    ) -> Observed {
        let all = |endpoint: &dyn Fn(RuntimeKind) -> (String, String)| {
            RuntimeKind::ALL
                .into_iter()
                .map(|kind| (kind, endpoint(kind)))
                .collect()
        };
        Observed {
            projected,
            store: store.clone(),
            tool_endpoints: all(&|kind| {
                let endpoint = tools.endpoint(kind);
                (endpoint.url().to_owned(), endpoint.authorization())
            }),
            hook: HookWatch(tools.hook_watch()),
        }
    }
}

/// The permission route, for the launch whose hook may call it now ([`Observed::hook`]).
#[cfg(feature = "test-support")]
pub struct HookWatch(Box<dyn Fn() -> Option<HookEndpoint> + Send + Sync>);

#[cfg(feature = "test-support")]
impl HookWatch {
    /// `None` while no launch holds a token.
    pub fn current(&self) -> Option<HookEndpoint> {
        (self.0)()
    }
}

#[cfg(feature = "test-support")]
impl std::fmt::Debug for HookWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookWatch").finish_non_exhaustive()
    }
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
            Self::parts_for(config, tools, owner)
        })
    }

    fn real_parts(config: &HostConfig, tools: &ToolServer) -> EngineParts {
        Self::parts_for(config, tools, &HostEnvironment::from_process())
    }

    fn parts_for(config: &HostConfig, tools: &ToolServer, owner: &HostEnvironment) -> EngineParts {
        let pi: Arc<dyn RuntimeAdapter> = Arc::new(
            PiAdapter::for_owner(config, owner.clone()).with_tools(tools.endpoint(RuntimeKind::Pi)),
        );
        let hermes: Arc<dyn RuntimeAdapter> = Arc::new(
            HermesAdapter::for_owner(config, owner.clone())
                .with_tools(tools.endpoint(RuntimeKind::Hermes)),
        );
        let adapters = HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)]);
        EngineParts::new(
            adapters,
            Arc::new(OllamaManager::new(OllamaConfig::for_host(
                &config.settings,
                &config.layout(),
            ))),
            SyncConfig::from_host_config(config),
        )
        // The one place the intent extractor and the page namer are chosen: the agent's
        // model on the Ollama on this machine only. Extraction runs on every interactive
        // turn; naming once per site a browser step opens.
        .with_local_model(Arc::new(intent::ollama::OllamaExtractor::new(
            &config.settings,
        )))
        .with_packaged_classifier()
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
        sync_setup: Some((secret_key, parts.sync)),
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
        permissions,
        intent: parts.intent,
        page_namer: parts.pages,
        classifier_source: Some(parts.classifier),
        classifier: None,
        page_subjects: facts::Subjects::new(),
        naming: HashSet::new(),
        launched: None,
        history,
    };
    rt.spawn(core.run(done_tx));

    let handle = EngineHandle {
        commands: commands_tx,
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    Ok((handle, extra))
}

enum Runtime {
    Stopped,
    /// `op`'s task ends a connection and stops the runtime `kind` ([`Core::stop`]); `then`
    /// follows once it ended. Nothing starts before.
    Stopping {
        op: u64,
        kind: RuntimeKind,
        then: AfterStop,
    },
    /// A launch task is running (optionally stopping a previous connection, then preparing
    /// and/or starting). `step` is `Some` while preparing.
    Starting {
        op: u64,
        why: StartReason,
        step: Option<String>,
    },
    Running(Arc<AcpConnection>),
    Backoff {
        until: Instant,
    },
    Failed {
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartReason {
    Initial,
    /// `RestartRuntime`.
    Manual,
    /// After an unplanned exit.
    Supervised,
    Switch,
    /// Restarting the previous runtime after a failed switch.
    RollBack,
}

/// What follows a stop.
enum AfterStop {
    /// The runtime stays failed for a reason of EVY's own ([`Core::stop_runtime_itself`]), told
    /// with how the stop went.
    Fail { why: String },
    /// `kind` starts, prepared first when `prepare`. A stop that failed starts nothing in a
    /// switch: the old runtime may still be running.
    Start {
        kind: RuntimeKind,
        reason: StartReason,
        prepare: bool,
    },
}

#[allow(
    clippy::large_enum_variant,
    reason = "a handful per turn or switch; boxing buys nothing"
)]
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
    /// What the owner asked for in the turn `generation`. Errors provide no coverage.
    Intent {
        generation: u64,
        conn_id: Option<u64>,
        /// An error is a failure's reason code only.
        result: Result<(intent::OwnerInput, intent::Candidates), String>,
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

#[allow(
    clippy::large_enum_variant,
    reason = "built and consumed once per loop iteration"
)]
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
    /// Taken by startup.
    sync_setup: Option<(SecretKey, SyncConfig)>,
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
    /// Context length the Hermes warning was last logged for.
    context_warned: Option<u64>,
    host_rank: watch::Receiver<Option<HostRankSample>>,
    scheduler: Scheduler,
    tool_server: ToolServer,
    tool_requests: mpsc::Receiver<ToolRequest>,
    permission_requests: PermissionReceiver,
    /// Grants, operations and audit history.
    permissions: PermissionStore,
    intent: Arc<dyn IntentExtractor>,
    /// The hook of the launch that is running or starting.
    launched: Option<hooks::Launched>,
    page_namer: Arc<dyn PageNamer>,
    /// Taken by startup.
    classifier_source: Option<ClassifierSource>,
    /// The local classifier once it is ready. `None` before that and when it could not load (see
    /// the [`classifier`] module).
    classifier: Option<Arc<dyn classifier::Score>>,
    /// Each site's subject, as the local model named it, for the life of the host process.
    /// Memory only, never logged.
    page_subjects: facts::Subjects,
    naming: HashSet<String>,
    /// Answers `HistoryRequest`s; stopped and joined before the lock is released.
    history: HistoryWorker,
}

impl Core {
    async fn run(mut self, done: oneshot::Sender<()>) {
        self.startup().await;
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

    async fn startup(&mut self) {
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

        if let Some((key, sync_config)) = self.sync_setup.take() {
            match SyncService::start(key, self.store.clone(), sync_config, self.log.clone()).await {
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
        self.start_classifier();

        self.model.start(self.log.clone());
        let mut model = self.model.status();
        self.snap.model = model.borrow_and_update().clone();
        self.model_rx = Some(model);
        self.check_model_context();

        self.launch(self.selected, StartReason::Initial, true);
        self.recover_schedules();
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
            } => self.admit_prompt(conversation_id, text, Vec::new(), None),
            Command::SendPromptWithSelections {
                conversation_id,
                text,
                selections,
            } => {
                let selections = selections
                    .into_iter()
                    .filter_map(approval::selection)
                    .collect();
                self.admit_prompt(conversation_id, text, selections, None);
            }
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
            TaskMsg::Progress { op, step } => {
                self.log.info(Component::Engine, step.clone());
                if let Runtime::Starting {
                    op: current,
                    step: Some(s),
                    ..
                } = &mut self.runtime
                    && *current == op
                {
                    *s = step;
                }
            }
            TaskMsg::Prepared { op } => {
                if let Runtime::Starting {
                    op: current, step, ..
                } = &mut self.runtime
                    && *current == op
                {
                    *step = None;
                }
            }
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
        if self.scheduler.tick_at <= now {
            self.tick_scheduler();
        }
        if self.refresh_at.is_some_and(|at| at <= now) {
            self.refresh_at = None;
            self.refresh();
        }
        if let Runtime::Backoff { until } = self.runtime
            && until <= now
        {
            self.snap.runtime.restart_count += 1;
            self.log.info(
                Component::Engine,
                format!("restarting {} after it stopped", self.kind),
            );
            self.launch(self.kind, StartReason::Supervised, false);
        }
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

    /// The connection in `Running`.
    fn conn(&self) -> Option<&Arc<AcpConnection>> {
        match &self.runtime {
            Runtime::Running(conn) => Some(conn),
            _ => None,
        }
    }

    fn next_op(&mut self) -> u64 {
        self.last_op += 1;
        self.last_op
    }

    /// Take the current connection out of `Running` (a planned stop: its exit is never
    /// supervised). The runtime becomes `Stopped` until the caller sets something else.
    fn take_conn(&mut self) -> Option<Arc<AcpConnection>> {
        self.forget_hook();
        match std::mem::replace(&mut self.runtime, Runtime::Stopped) {
            Runtime::Running(conn) => Some(conn),
            _ => None,
        }
    }

    /// The snapshot shows `kind` about to start, with nothing known of its run yet.
    fn show_starting(&mut self, kind: RuntimeKind) {
        if kind != self.kind {
            self.kind = kind;
            self.snap.runtime.description = Some(self.adapter(kind).describe());
        }
        let status = &mut self.snap.runtime;
        status.agent = None;
        status.session_id = None;
        status.context_used = None;
        status.context_size = None;
        status.started_at_ms = None;
    }

    /// Ends `conn` (when there is one) and stops `kind`'s adapter in a task of its own; `then`
    /// follows once that ended ([`Core::on_stopped`]).
    fn stop(&mut self, conn: Option<Arc<AcpConnection>>, kind: RuntimeKind, then: AfterStop) {
        let op = self.next_op();
        match &then {
            AfterStop::Start { kind, .. } => self.show_starting(*kind),
            AfterStop::Fail { .. } => {
                self.snap.runtime.agent = None;
                self.snap.runtime.started_at_ms = None;
            }
        }
        self.runtime = Runtime::Stopping { op, kind, then };
        let adapter = self.adapter(kind);
        let grace = self.config.settings.engine().stop_grace;
        self.spawn_task(
            async move {
                let stopped = match conn {
                    Some(conn) => Some(conn.shutdown(grace).await),
                    None => None,
                };
                let (left, cleanup) = match adapter.stop().await {
                    Ok(left) => (left, None),
                    Err(e) => (LeftRunning::default(), Some(format!("{e:#}"))),
                };
                TaskMsg::Stopped {
                    op,
                    stopped,
                    left,
                    cleanup,
                }
            },
            move |panic| TaskMsg::Stopped {
                op,
                stopped: None,
                left: LeftRunning::default(),
                cleanup: Some(panic),
            },
        );
    }

    /// The stop `op` ended: what was to follow it does.
    fn on_stopped(
        &mut self,
        op: u64,
        stopped: Option<crate::acp::Stopped>,
        left: &LeftRunning,
        cleanup: Option<String>,
    ) {
        if !matches!(self.runtime, Runtime::Stopping { op: current, .. } if current == op) {
            return;
        }
        let Runtime::Stopping {
            kind: stopped_kind,
            then,
            ..
        } = std::mem::replace(&mut self.runtime, Runtime::Stopped)
        else {
            return;
        };
        match then {
            AfterStop::Fail { why } => {
                let text = self.stopped_text(&why, &hooks::how_it_stopped(stopped, left, cleanup));
                self.log.warn(Component::Engine, text.clone());
                self.runtime = Runtime::Failed { error: text };
            }
            AfterStop::Start {
                kind,
                reason,
                prepare,
            } => match cleanup {
                // A switch must not start the target while the old runtime may still be
                // running: the selection would move to the target and quitting would stop only
                // the target.
                Some(e) if reason == StartReason::Switch => {
                    self.on_switch_started(Err(anyhow!("stopping {stopped_kind}: {e}")));
                }
                cleanup => {
                    if let Some(e) = cleanup {
                        let line = format!("stopping {stopped_kind}: {e}");
                        self.log.warn(Component::Engine, line);
                    }
                    self.launch(kind, reason, prepare);
                }
            },
        }
    }

    /// Starts `kind` (prepared first when `prepare`) in a task of its own.
    fn launch(&mut self, kind: RuntimeKind, why: StartReason, prepare: bool) {
        let op = self.next_op();
        self.show_starting(kind);
        self.runtime = Runtime::Starting {
            op,
            why,
            step: prepare.then(|| preparing(kind)),
        };

        let target = self.adapter(kind);
        let hook = self.issue_hook(kind);
        let tx = self.tasks_tx.clone();
        let log = self.log.clone();
        let work = async move {
            if prepare {
                let progress_tx = tx.clone();
                let progress = ProgressSink::new(move |step| {
                    let _ = progress_tx.send(TaskMsg::Progress { op, step });
                });
                if let Err(e) = target.prepare(&progress).await {
                    let result = Err(e.context(format!("preparing {kind}")));
                    return TaskMsg::Started { op, result };
                }
                let _ = tx.send(TaskMsg::Prepared { op });
            }
            let result = target
                .start(log, hook)
                .await
                .with_context(|| format!("starting {kind}"));
            TaskMsg::Started { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::Started {
            op,
            result: Err(anyhow!("starting {kind} panicked: {panic}")),
        });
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

    fn on_started(&mut self, op: u64, result: Result<StartedRuntime>) {
        let why = match &self.runtime {
            Runtime::Starting {
                op: current, why, ..
            } if *current == op => *why,
            _ => {
                if result.is_ok() {
                    // Dropping it kills the child.
                    self.log.warn(
                        Component::Engine,
                        "discarding a runtime that started after it was abandoned",
                    );
                }
                return;
            }
        };
        if result.is_err() {
            self.forget_hook();
        }
        match why {
            StartReason::Initial | StartReason::Manual | StartReason::Supervised => match result {
                Ok(started) => {
                    self.restart_failures = 0;
                    self.set_running(started);
                }
                Err(e) if why == StartReason::Supervised => {
                    self.restart_failures += 1;
                    self.log.warn(Component::Engine, format!("{e:#}"));
                    self.schedule_restart(&format!("{e:#}"));
                }
                Err(e) => {
                    self.log.error(Component::Engine, format!("{e:#}"));
                    self.runtime = Runtime::Failed {
                        error: format!("{e:#}"),
                    };
                }
            },
            StartReason::Switch => self.on_switch_started(result),
            StartReason::RollBack => self.on_rollback_started(result),
        }
    }

    fn set_running(&mut self, started: StartedRuntime) {
        let StartedRuntime {
            conn,
            info,
            first_step,
        } = started;
        if let Some(launched) = self.launched.as_mut() {
            launched.first_step = Some(first_step);
        }
        self.log.info(
            Component::Engine,
            format!(
                "{} is ready ({} {}, connection {})",
                self.kind,
                info.name,
                info.version,
                conn.id()
            ),
        );
        self.snap.runtime.agent = Some(info);
        self.snap.runtime.started_at_ms = Some(self.clock.now_ms());
        self.runtime = Runtime::Running(Arc::new(conn));
    }

    /// The current connection exited. Only the connection in `Running` is watched, so this is
    /// never a planned stop.
    fn on_conn_closed(&mut self, conn_id: u64, reason: &str) {
        if self.conn().is_none_or(|conn| conn.id() != conn_id) {
            return;
        }
        let kind = self.kind;
        self.log.warn(
            Component::Engine,
            format!("{kind} stopped unexpectedly: {reason}"),
        );
        self.forget_hook();
        self.snap.runtime.agent = None;
        self.snap.runtime.started_at_ms = None;
        if self.closing.is_some() {
            self.runtime = Runtime::Stopped;
        } else {
            self.schedule_restart(reason);
        }
        if self.turn.is_some() {
            self.fail_turn(format!(
                "EVY stopped unexpectedly while answering ({reason})."
            ));
        }
    }

    fn backoff(&self) -> Vec<Duration> {
        restart_delays(
            self.hooks.restart_backoff.as_deref(),
            self.config.settings.engine(),
        )
    }

    fn schedule_restart(&mut self, error: &str) {
        let delays = self.backoff();
        let kind = self.kind;
        if let Some(delay) = delays.get(self.restart_failures) {
            self.log.info(
                Component::Engine,
                format!(
                    "restarting {kind} in {} ms (attempt {} of {})",
                    delay.as_millis(),
                    self.restart_failures + 1,
                    delays.len()
                ),
            );
            self.runtime = Runtime::Backoff {
                until: self.clock.now() + *delay,
            };
        } else {
            self.log.error(
                Component::Engine,
                format!(
                    "{kind} could not be restarted after {} attempts",
                    delays.len()
                ),
            );
            self.runtime = Runtime::Failed {
                error: format!("{kind} keeps stopping: {error}"),
            };
        }
    }

    fn restart_runtime(&mut self) {
        if self.closing.is_some() {
            return;
        }
        if self.switch.is_some() {
            self.log.warn(
                Component::Engine,
                "restart refused: a runtime switch is running",
            );
            return;
        }
        if matches!(self.runtime, Runtime::Starting { .. }) {
            self.log.info(
                Component::Engine,
                format!("{} is already starting", self.kind),
            );
            return;
        }
        let kind = self.kind;
        let restart = AfterStop::Start {
            kind,
            reason: StartReason::Manual,
            prepare: true,
        };
        self.restart_failures = 0;
        self.snap.runtime.restart_count = 0;
        if let Runtime::Stopping { then, .. } = &mut self.runtime {
            *then = restart;
            return;
        }
        self.log
            .info(Component::Engine, format!("restarting {kind} on request"));
        if self.turn.is_some() {
            self.cancel_turn();
            self.finish_turn(turn::TurnEnd::Failed {
                error: "EVY restarted before finishing this reply.".to_owned(),
                cancelled: true,
            });
        }
        let conn = self.take_conn();
        self.stop(conn, kind, restart);
    }

    fn runtime_state(&self) -> RuntimeState {
        match &self.runtime {
            Runtime::Stopped
            | Runtime::Stopping {
                then: AfterStop::Fail { .. },
                ..
            } => RuntimeState::Stopped,
            Runtime::Stopping {
                then:
                    AfterStop::Start {
                        kind,
                        prepare: true,
                        ..
                    },
                ..
            } => RuntimeState::Preparing {
                step: preparing(*kind),
            },
            Runtime::Stopping { .. } => RuntimeState::Starting,
            Runtime::Starting { step: Some(s), .. } => RuntimeState::Preparing { step: s.clone() },
            Runtime::Starting { step: None, .. } | Runtime::Backoff { .. } => {
                RuntimeState::Starting
            }
            Runtime::Failed { error } => RuntimeState::Failed {
                error: error.clone(),
            },
            Runtime::Running(_) => {
                if self.switch.as_ref().is_some_and(Switch::draining) {
                    RuntimeState::Draining
                } else if self.turn.is_some() {
                    RuntimeState::Busy
                } else {
                    RuntimeState::Ready
                }
            }
        }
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
                        crate::api::LogLevel::Error,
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
        if self.selected != RuntimeKind::Hermes {
            return;
        }
        let expected = self.config.settings.model().ollama_context();
        if let Some(len) = self.snap.model.context_length
            && len < expected
            && self.context_warned != Some(len)
        {
            self.context_warned = Some(len);
            self.log.warn(
                Component::Engine,
                format!(
                    "the model serves a {len}-token context but Hermes expects {expected}; \
                     long chats may be cut short"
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
        if let Some(turn) = &self.turn {
            let conversation_id = turn.conversation_id.clone();
            self.turn = None;
            self.emit(Event::TurnFailed {
                conversation_id,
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

/// The step the owner is shown until `kind`'s own preparation names one.
fn preparing(kind: RuntimeKind) -> String {
    format!("preparing {kind}…")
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

fn restart_delays(hook: Option<&[Duration]>, settings: &EngineSettings) -> Vec<Duration> {
    hook.map_or_else(|| settings.restart_backoff.clone(), <[Duration]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap()
    }

    fn millis(key: &str) -> Vec<Duration> {
        serde_json::from_value::<Vec<u64>>(fixture()[key].clone())
            .unwrap()
            .into_iter()
            .map(Duration::from_millis)
            .collect()
    }

    #[test]
    fn hook_delays_take_precedence_over_derived_ones() {
        let settings = crate::config::Settings::defaults();
        let engine = settings.engine();
        assert_eq!(restart_delays(None, engine), millis("restart_delays_ms"));
        let hook = millis("hook_restart_delays_ms");
        assert_eq!(restart_delays(Some(&hook), engine), hook);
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
            crate::runtime::browser::BrowserTarget::idle(&named),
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
