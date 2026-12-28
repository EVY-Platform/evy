//! The engine: one `select!` loop that owns all host state (`Core`).
//!
//! The loop never waits. Long work (prepare, start, stop, import, load) runs in spawned tasks that
//! report back as `TaskMsg`s tagged with an operation id, so `CancelTurn` is always handled
//! promptly and a late answer for an abandoned operation is recognised and dropped.
//!
//! One turn runs at a time per host (`turn.rs`); a prompt sent meanwhile waits in line
//! (`waiting.rs`) or joins it (`steer.rs`). Starting, stopping and restarting the runtime is in
//! `supervise.rs`, what EVY does for a part that failed in `fixes.rs`, runtime switches in
//! `switch.rs`, updates of the installed tools in `tools.rs`, peers in `peers.rs`, saved chats and
//! permission history in `history.rs`, native tool calls in `approval.rs` and `hooks.rs`, my Google
//! account in `accounts.rs`.

mod accounts;
mod accounts_state;
mod admission;
mod agent_fixes;
mod approval;
pub(crate) mod audit;
mod browser_state;
mod browser_tools;
mod check_session;
mod checks;
mod classifier;
mod clock;
mod consent;
mod data_folder;
pub(crate) mod facts;
mod first_start;
mod fixes;
mod fixes_held;
mod fixes_said;
mod fixes_state;
pub(crate) mod grants;
mod health;
mod health_state;
mod history;
mod hooks;
pub(crate) mod intent;
mod launched;
mod local_file;
mod local_model;
mod messages;
mod messages_state;
mod missed;
mod missed_state;
mod model_change;
mod model_fixes;
mod opening;
pub(crate) mod operations;
mod pair;
mod pair_state;
mod parts;
mod pause;
mod peers;
pub(crate) mod policy;
#[cfg(feature = "test-support")]
mod records;
mod recover;
mod recover_state;
mod scheduler;
#[cfg(feature = "test-support")]
pub mod scripts;
mod shutdown;
mod source_change;
mod sources;
mod standing_in;
mod standing_state;
mod steer;
mod steer_state;
mod step_checker;
mod step_checker_state;
mod supervise;
mod switch;
mod switch_state;
mod texts;
mod tools;
mod tools_state;
mod turn;
mod turn_state;
mod updates;
mod updates_state;
mod waiting;
mod waiting_state;

pub use checks::{CheckFault, Checked, HostChecks, PartChecks};
/// Where `scripts/fetch-classifier.sh` puts the native library, for tests.
#[cfg(feature = "test-support")]
pub use classifier::fetched_library_dir;
/// The classifier as the engine starts it, for the test that measures it.
#[cfg(feature = "test-support")]
pub use classifier::program::Measured as MeasuredClassifier;
pub use classifier::reference as permission_reference;
#[cfg(feature = "test-support")]
pub use classifier::scripted as classifier_script;
/// What `evy-classifier` does.
pub use classifier::serve::run_program as classifier_program;
pub use clock::Clock;
#[cfg(feature = "test-support")]
pub use clock::ClockHand;
pub use fixes_state::{Applies, FixFailed, FixHandler, FixWork, Need, ToolNeed};
pub use history::Gate;
pub use parts::{EngineHooks, EngineParts, Projected};
#[cfg(feature = "test-support")]
pub use parts::{HookWatch, Observed};
#[cfg(feature = "test-support")]
pub use records::{AuditRecord, PermissionRecords};

use std::any::Any;
use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::io::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::record::{Record, short_id};
use evy_contracts::runtime_names::RuntimeKind;
use futures::FutureExt as _;
use iroh::SecretKey;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::acp::TurnEvent;
use crate::api::{
    Command, Commands, Event, HistoryRequest, HostSnapshot, StartFailure, StartPart, StoreName,
};
use crate::channel;
use crate::config::{Component, HostConfig};
use crate::host_rank::HostRankSample;
use crate::log::{LogLine, LogSink};
use crate::model::ModelManager;
use crate::runtime::process::LeftRunning;
use crate::runtime::{RuntimeAdapter, StartedRuntime};
use crate::store::{Store, database_failed};
use crate::sync::{SyncConfig, SyncService};
use crate::tools::permissions::{HookRequest, PermissionReceiver};
use crate::tools::{ToolRequest, ToolServer};

/// The embedded resources of the engine's private modules, for the test that loads them all.
#[cfg(test)]
pub(crate) fn force_contracts() {
    use std::sync::LazyLock;
    LazyLock::force(&policy::table::PERMISSIONS);
    LazyLock::force(&grants::PERMISSION_STORE);
    LazyLock::force(&intent::contract::INTENT);
    LazyLock::force(&intent::contract::PAGE_SUBJECT);
    LazyLock::force(&intent::steer::STEER);
    LazyLock::force(&facts::contract::TOOL_FACTS);
    LazyLock::force(&texts::TEXT);
    classifier::force_contracts();
}

use data_folder::Folder;
use history::HistoryWorker;
use parts::ClassifierSource;
use peers::{PeerBook, Unchanged};
use scheduler::Scheduler;
use sources::{check_left, conn_closed, recv_turn, watch_changed};
use supervise::{AfterStop, Preparation, Runtime, StartReason};
use switch_state::Switch;
use tools_state::{ToolMsg, Tools};
use turn::{SessionReady, Turn};
use waiting_state::WaitingLine;

#[derive(Debug)]
pub struct EngineHandle {
    /// Dropping every sender before `Command::Shutdown` stops the engine abruptly (host death).
    /// After `Shutdown` the engine finishes the graceful stop with no sender left.
    pub commands: Commands,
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

enum TaskMsg {
    Progress {
        op: u64,
        step: String,
    },
    Prepared {
        op: u64,
    },
    Tools(ToolMsg),
    Accounts(accounts_state::AccountsMsg),
    Health(health_state::HealthMsg),
    Fix(fixes_state::FixMsg),
    Pair(pair_state::PairMsg),
    /// A preparation looked for its programs, whether or not it succeeded, and they are saved.
    Programs,
    Started {
        op: u64,
        result: Result<Box<StartedRuntime>>,
    },
    SwitchPrepared {
        op: u64,
        result: Result<()>,
    },
    Session {
        op: u64,
        result: std::result::Result<SessionReady, turn::OpenFailed>,
    },
    Intent(approval::Reading),
    /// Whether the message `message_id`, sent during the turn `generation`, is about its task.
    SteerRead {
        generation: u64,
        conn_id: Option<u64>,
        message_id: String,
        result: intent::steer::SteerReading,
    },
    /// What the local model named a site's subject, as its answer to the question `number`.
    PageSubject {
        site: String,
        number: u64,
        result: Result<String, intent::Failure>,
    },
    /// The classifier loaded (with a line for the log) or why it could not.
    ClassifierStarted {
        result: step_checker_state::Started,
    },
    Classified(approval::Classified),
    /// Whether there is a browser by now: `None` when the look did not end within `tools.observe_wait`.
    BrowserLooked {
        there: Option<bool>,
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

impl TaskMsg {
    /// Why work that uses the chat store failed.
    fn error(&self) -> Option<&anyhow::Error> {
        match self {
            TaskMsg::Started { result, .. } => result.as_ref().err(),
            TaskMsg::SwitchPrepared { result, .. } => result.as_ref().err(),
            TaskMsg::Session { result, .. } => result.as_ref().err().map(|failed| &failed.error),
            _ => None,
        }
    }
}

enum Input {
    /// `None`: every command sender is gone.
    Command(Option<Command>),
    Task(TaskMsg),
    /// `None`, for both queues: the tool server is gone.
    Tool(Option<ToolRequest>),
    Permission(Option<HookRequest>),
    CheckLeft,
    /// From the active turn's stream (`None` if it closed without `Done`).
    Turn(Option<TurnEvent>),
    ConnClosed {
        conn_id: u64,
        reason: String,
    },
    StoreChanged,
    Log(LogLine),
    /// From a part that works beside the loop.
    Failed(StartFailure),
    /// `false`: the watch's sender is gone.
    Peers(bool),
    Model(bool),
    Timer,
}

enum Exit {
    Shutdown,
    Abort(&'static str),
    /// A required part failed: the start screen says so.
    Failed(StartFailure),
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
    folder: Arc<Folder>,
    log: LogSink,

    commands: mpsc::UnboundedReceiver<Command>,
    failures_tx: mpsc::UnboundedSender<StartFailure>,
    failures: mpsc::UnboundedReceiver<StartFailure>,
    tasks_tx: mpsc::UnboundedSender<TaskMsg>,
    tasks_rx: mpsc::UnboundedReceiver<TaskMsg>,
    store_feed: broadcast::Receiver<Record>,
    log_rx: mpsc::UnboundedReceiver<LogLine>,
    peers_rx: Option<watch::Receiver<Vec<crate::api::PeerStatus>>>,
    /// `None` until the model manager is started.
    model_rx: Option<watch::Receiver<crate::api::model::ModelStatus>>,
    /// What the fixes of the model go by.
    model_failure: model_fixes::Failure,
    browser: browser_state::BrowserState,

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
    /// The agent I chose, as it is saved. Only I change it.
    selected: RuntimeKind,
    /// The other agent, while EVY uses it instead ([`Core::in_use`]).
    standing: standing_state::Standing,
    /// The runtime `runtime` refers to: the one in use, or the switch target while a switch
    /// starts it.
    kind: RuntimeKind,
    runtime: Runtime,
    turn: Option<Turn>,
    waiting: WaitingLine,
    steer_reader: Arc<dyn intent::steer::SteerReader>,
    makers: parts::Makers,
    choosing: pair_state::Choosing,
    switch: Option<Switch>,
    restart_failures: usize,
    /// `Shutdown` received; deadline for the active turn to finish.
    closing: Option<Instant>,
    /// Set while an input was handled: the loop ends with this. The first one counts.
    stop: OnceLock<Exit>,
    /// Every sender was dropped after `Shutdown`: nothing more can arrive.
    commands_closed: bool,
    refresh_at: Option<Instant>,
    store_changed: bool,
    host_rank: watch::Receiver<Option<HostRankSample>>,
    scheduler: Scheduler,
    tools: Tools,
    accounts: accounts_state::Accounts,
    health: health_state::Health,
    fixes: fixes_state::Fixes,
    tool_server: ToolServer,
    tool_requests: mpsc::Receiver<ToolRequest>,
    permission_requests: PermissionReceiver,
    approvals: approval::Services,
    checker: step_checker_state::StepChecker,
    /// The hook of the launch that is running or starting.
    launched: Option<launched::Launched>,
    /// The agent that is tried beside the one in use.
    trial: Option<updates_state::Trial>,
    /// Answers `HistoryRequest`s; stopped and joined before the lock is released.
    history: HistoryWorker,
}

impl Core {
    async fn run(
        mut self,
        key: SecretKey,
        sync: SyncConfig,
        done: oneshot::Sender<()>,
        ended: oneshot::Sender<Option<StartFailure>>,
    ) {
        self.startup(key, sync).await;
        let exit = loop {
            if let Some(exit) = self.stop.take() {
                break exit;
            }
            if self.closing.is_some() && self.turn.as_ref().is_none_or(Turn::paused) {
                break Exit::Shutdown;
            }
            self.reap_tasks();
            self.run_checks();
            self.note_able();
            self.publish();
            let input = self.next_input().await;
            // A question whose deadline passed is retired before any input can answer it.
            self.expire_approvals();
            if let Some(exit) = self.handle(input) {
                self.end(exit);
            }
            if self.stop.get().is_none() {
                self.pause_for_parts();
                self.start_fixes();
                self.use_checked_pair();
                self.use_account();
                self.resume_turn();
                self.continue_switch();
                self.steer_next();
                self.start_waiting();
                self.start_tool_work();
                self.come_back();
            }
        };
        self.history.signal_stop();
        let failure = match exit {
            Exit::Shutdown => self.shutdown().await,
            Exit::Abort(why) => self.abort(why).await,
            Exit::Failed(failure) => self.fail(failure).await,
        };
        // Whoever waits for the end may open the stores next: these are closed by then.
        drop(self);
        channel::answer(done, ());
        channel::answer(ended, failure);
    }

    /// Starts sync, cleans up after both adapters, then prepares and starts the saved runtime.
    async fn startup(&mut self, key: SecretKey, sync: SyncConfig) {
        let dir = self.config.data_dir.display().to_string();
        self.log.info(
            Component::Engine,
            format!(
                "starting host {} ({}) in {dir}; runtime {}",
                self.config.name,
                short_id(&self.host_id),
                self.in_use()
            ),
        );

        self.folder.log_holds(&self.log);
        if let Some(other) = self.standing.agent().cloned() {
            self.agent_failed(self.selected, other.reason);
        }
        self.keep_holds();

        if let Err(failure) = self.start_sync(key, sync).await {
            return self.end(Exit::Failed(failure));
        }

        let mut not_cleaned = None;
        for kind in RuntimeKind::ALL {
            let adapter = self.adapter(kind);
            let (left, failed) = match AssertUnwindSafe(adapter.cleanup(self.log.clone()))
                .catch_unwind()
                .await
            {
                Ok(Ok(left)) if left.0.is_empty() => continue,
                Ok(Ok(left)) => (left, None),
                Ok(Err(e)) => (LeftRunning::default(), Some(format!("{e:#}"))),
                Err(panic) => {
                    let why = panic_message(panic.as_ref());
                    (LeftRunning::default(), Some(why))
                }
            };
            let error = supervise::still_running(&left, failed);
            let line = format!("cleaning up {kind} leftovers: {error}");
            self.log.error(Component::Engine, line);
            if kind == self.in_use() {
                not_cleaned = Some(error.to_string());
            }
        }

        if !self.refresh_grants() {
            return;
        }
        self.begin_first_start().await;
        self.start_checker();
        self.load_accounts();

        // EVY's copy of the model is made with the runtime's context, so no copy is made with settings the
        // runtime refuses. The launch below fails on them and says why.
        if self.adapter(self.in_use()).check_settings().is_ok() {
            self.start_model();
        }

        if let Some(error) = not_cleaned {
            self.set_failed(error);
        } else {
            self.launch(self.in_use(), StartReason::Initial, Preparation::Ensure);
        }
        self.recover_schedules();
    }

    async fn start_sync(&mut self, key: SecretKey, sync: SyncConfig) -> Result<(), StartFailure> {
        let sync = SyncService::start(key, self.store.clone(), sync, self.log.clone())
            .await
            .map_err(|e| StartFailure::new(StartPart::Sync, &e))?;
        sync.report_to(self.failures_tx.clone());
        (self.peers.allow_all(&sync)).map_err(|e| StartFailure::new(StartPart::Sync, &e))?;
        let addrs = sync.bound_addrs();
        let mut peers = (self.hooks.sync_status.clone()).unwrap_or_else(|| sync.peers());
        self.snap.peers.clone_from(&peers.borrow_and_update());
        self.peers_rx = Some(peers);
        self.sync = Some(sync);
        if addrs.is_empty() {
            return Ok(());
        }
        let mut text = String::new();
        for addr in &addrs {
            text.extend([addr.to_string().as_str(), "\n"]);
        }
        let path = self.config.layout().sync_addr();
        std::fs::write(&path, text).map_err(|e| {
            let error = anyhow::Error::new(e).context("writing the sync addresses");
            StartFailure::at(StartPart::DataFolder, &path, &error)
        })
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
            Some(failure) = self.failures.recv() => Input::Failed(failure),
            Some(msg) = self.tasks_rx.recv() => Input::Task(msg),
            event = recv_turn(stream) => Input::Turn(event),
            () = check_left(waiting) => Input::CheckLeft,
            request = self.tool_requests.recv() => Input::Tool(request),
            request = self.permission_requests.recv() => Input::Permission(request),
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
            Input::Tool(Some(request)) => self.on_tool_request(request),
            Input::Permission(Some(request)) => self.on_permission(request),
            Input::Tool(None) | Input::Permission(None) => {
                let error = anyhow!("the tool server stopped");
                return Some(Exit::Failed(StartFailure::new(StartPart::Host, &error)));
            }
            Input::Failed(failure) => return Some(Exit::Failed(failure)),
            Input::CheckLeft => self.on_check_left(),
            Input::ConnClosed { conn_id, reason } => self.on_conn_closed(conn_id, &reason),
            Input::StoreChanged => {
                self.store_changed = true;
                self.schedule_refresh();
            }
            Input::Log(line) => self.on_log(line),
            Input::Peers(true) => self.schedule_refresh(),
            Input::Peers(false) => {
                let error = anyhow!("sync stopped");
                return Some(Exit::Failed(StartFailure::new(StartPart::Sync, &error)));
            }
            Input::Model(ok) => match &mut self.model_rx {
                Some(rx) if ok => {
                    let was_loaded = self.snap.model.loaded;
                    self.snap.model = rx.borrow_and_update().clone();
                    self.follow_copy();
                    self.note_loaded(was_loaded);
                }
                _ => self.model_rx = None,
            },
            Input::Timer => return self.on_timer(),
        }
        None
    }

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            Command::SendPrompt(prompt) => self.take_prompt(prompt),
            Command::WithdrawWaiting { message_id } => self.withdraw_waiting(&message_id),
            Command::CancelTurn => self.cancel_turn(),
            Command::SwitchRuntime(to) => self.request_switch(to),
            Command::RestartRuntime => self.restart_by_me(),
            Command::UseEvysModel => self.use_evys_model(),
            Command::ListModels { address } => self.list_models(&address),
            Command::ChangeModel(pair) => self.change_pair(pair),
            Command::ChooseSource { layer, source } => self.choose_source(layer, source),
            Command::StopInstall => self.stop_install(),
            Command::CheckTools => self.tools.ask_check(),
            Command::CheckPart(part) => self.request_full_check(part, health_state::Asker::Owner),
            Command::ChangeTool { tool, action } => self.ask_change(&tool, action),
            Command::AddPeer(id) => self.add_peer(&id),
            Command::RemovePeer(id) => self.remove_peer(&id),
            Command::AnswerMessage {
                message,
                revision,
                choice,
            } => self.answer_message(&message, revision, &choice),
            Command::ResolvePermission { request, decision } => {
                self.resolve_permission(&request, decision);
            }
            Command::RevokeGrant { grant } => self.revoke_grant(grant),
            Command::ConnectGoogle => self.connect_google(),
            Command::DisconnectGoogle => self.disconnect_google(),
            Command::Shutdown => {
                if self.closing.is_none() {
                    self.log.info(Component::Engine, "shutdown requested");
                    self.closing =
                        Some(self.clock.now() + self.config.settings.engine().shutdown_turn_wait);
                    // One that is paused starts again when EVY does.
                    if self.turn.as_ref().is_some_and(|turn| !turn.paused()) {
                        self.cancel_turn();
                    }
                }
            }
        }
    }

    fn on_task(&mut self, msg: TaskMsg) {
        if let Some(error) = msg.error().filter(|error| database_failed(error)) {
            return self.store_failed(StoreName::Chat, error);
        }
        match msg {
            TaskMsg::Progress { op, step } => self.on_progress(op, step),
            TaskMsg::Tools(msg) => self.on_tools(msg),
            TaskMsg::Accounts(msg) => self.on_accounts(msg),
            TaskMsg::Health(msg) => self.on_health(msg),
            TaskMsg::Fix(msg) => self.on_fix(msg),
            TaskMsg::Pair(msg) => self.on_pair(msg),
            TaskMsg::Prepared { op } => self.on_prepared(op),
            TaskMsg::Programs => self.on_programs(),
            TaskMsg::Started { op, result } => self.on_started(op, result.map(|started| *started)),
            TaskMsg::SwitchPrepared { op, result } => self.on_switch_prepared(op, result),
            TaskMsg::Session { op, result } => self.on_session(op, result),
            TaskMsg::Intent(reading) => self.on_intent(reading),
            TaskMsg::SteerRead {
                generation,
                conn_id,
                message_id,
                result,
            } => self.on_steer_read(generation, conn_id, &message_id, result),
            TaskMsg::PageSubject {
                site,
                number,
                result,
            } => self.on_page_subject(&site, number, result),
            TaskMsg::ClassifierStarted { result } => self.on_checker_started(result),
            TaskMsg::Classified(answer) => self.on_classified(answer),
            TaskMsg::BrowserLooked { there } => self.on_browser_looked(there),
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
        if self.scheduler.tick_at <= now
            && let Some(due) = self.tick_scheduler()
        {
            self.admit_scheduled(due.conversation_id, due.prompt, due.turn);
        }
        if self.refresh_at.is_some_and(|at| at <= now) {
            self.refresh_at = None;
            self.refresh();
        }
        self.end_backoff(now);
        self.end_silent_preparations(now);
        self.end_checks(now);
        (self.tools).check_when_due(now, self.config.settings.engine().tool_updates.check_every);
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
            Runtime::Backoff { until, .. } => Some(until),
            _ => None,
        };
        let closing = self.closing.filter(|_| self.turn.is_some());
        let checks = self.health.deadline();
        let question = self.turn.as_ref().and_then(|t| t.approvals.deadline());
        [
            self.attach_deadline(),
            self.refresh_at,
            backoff,
            self.preparation_deadline(),
            closing,
            question,
            Some(self.scheduler.tick_at),
            self.tools.check_at,
            self.fix_deadline(),
            self.closing.is_none().then_some(checks),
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
            channel::tell(&tx, msg);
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

    /// Recomputes the snapshot, after every input, and publishes it only when it changed.
    fn publish(&mut self) {
        self.snap.host_rank = *self.host_rank.borrow();
        self.snap.selected_runtime = self.selected;
        self.snap.standing_in = self.standing.agent().cloned();
        self.snap.runtime.kind = self.kind;
        self.snap.runtime.state = self.runtime_state();
        self.snap.active_turn = self.turn.as_ref().map(Turn::shown);
        self.snap.pending_approvals = self.turn.as_ref().map_or_default(|t| t.approvals.views());
        self.snap.parts = self.part_health();
        self.snap.installing = self.installing().map(str::to_owned);
        self.snap.blocked = self.blocked();
        self.snap.no_switch = self.no_switch(self.snap.blocked.as_ref());
        self.snap.model_use.no_change = self.no_model_change();
        self.snap.model_use.no_pair_change = self.no_pair_change();
        self.snap.sources.no_change = self.no_source_change();
        self.show_tools();
        self.snap.google = self.accounts.shown();
        if let Some(line) = self.waiting.changed() {
            self.snap.waiting = line;
        }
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

    /// Store counts, cursors, peers and `Event::StoreChanged` are refreshed at most every
    /// `refresh_interval`, so a sync backlog of thousands of records does not rebuild the snapshot
    /// per record.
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
        match self.store.counts().context("counting the saved chats") {
            Ok(counts) => self.snap.counts = counts,
            Err(e) => self.store_failed(StoreName::Chat, &e),
        }
        match self.store.cursors().context("reading the sync cursors") {
            Ok(cursors) => self.snap.cursors = cursors,
            Err(e) => self.store_failed(StoreName::Chat, &e),
        }
        if let Some(rx) = &mut self.peers_rx {
            self.snap.peers.clone_from(&rx.borrow_and_update());
        }
    }

    fn emit(&self, event: Event) {
        channel::tell(&self.events, event);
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

    fn add_peer(&mut self, id: &str) {
        let id = id.trim();
        let added = self.peers.add(id, self.sync.as_ref());
        self.on_peer_changed(id, "added", added);
    }

    fn remove_peer(&mut self, id: &str) {
        let id = id.trim();
        let removed = self.peers.remove(id, self.sync.as_ref());
        self.on_peer_changed(id, "removed", removed);
    }

    fn on_peer_changed(&mut self, id: &str, done: &str, changed: Result<(), Unchanged>) {
        match changed {
            Ok(()) => {
                let line = format!("peer {} {done}", short_id(id));
                self.log.info(Component::Engine, line);
            }
            Err(Unchanged::Refused(e)) => {
                let line = format!("peer not {done}: {e:#}");
                self.log.warn(Component::Engine, line);
            }
            Err(Unchanged::Failed(failure)) => self.end(Exit::Failed(failure)),
        }
        self.schedule_refresh();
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
