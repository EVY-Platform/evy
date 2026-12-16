//! The UI contract: commands into the engine, events out of it, the published [`HostSnapshot`],
//! [`HistoryRequest`]s for saved chats and permission history.
//!
//! The desktop app depends only on these types and an [`crate::engine::EngineHandle`] made of
//! channel ends, so view tests can drive it with a fake engine.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::acp::AgentInfo;
use crate::config::Settings;
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::host_rank::HostRankSample;
use crate::record::now_ms;
use crate::runtime::{RuntimeDescription, RuntimeKind};
use crate::schedule::Occurrence;
use crate::store::StoreCounts;

// ---------------------------------------------------------------------------------------------
// Commands and events
// ---------------------------------------------------------------------------------------------

/// UI → engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// `None` starts a new conversation (its id is announced by `Event::TurnStarted`).
    SendPrompt {
        conversation_id: Option<String>,
        text: String,
    },
    /// Like `SendPrompt`, with what I selected in the app (an offer, an account, a document) as
    /// the host verified it. A selection is how "buy this" is tied to exact terms.
    SendPromptWithSelections {
        conversation_id: Option<String>,
        text: String,
        selections: Vec<PromptSelection>,
    },
    /// Cancel the active turn, if any.
    CancelTurn,
    /// Hot-swap the runtime. A no-op if it is already selected; refused while another switch runs.
    SwitchRuntime(RuntimeKind),
    /// Restart the current runtime and reset the supervision backoff counter.
    RestartRuntime,
    /// Allowlist a peer host ID (saved in settings) and start syncing with it.
    AddPeer(String),
    /// Remove a peer from the allowlist and close its connection.
    RemovePeer(String),
    /// Answer the missed-run question for one schedule version: one catch-up run, or none.
    ResolveMissed { version: String, run: bool },
    /// My answer to one pending permission question. Stale or unknown keys are ignored.
    ResolvePermission {
        request: ApprovalKey,
        decision: OwnerDecision,
    },
    /// Withdraw a permission I asked EVY to remember. Takes effect before the next access.
    /// Answered with [`Event::GrantRevoked`]: a confirmed withdrawal removes the grant even if
    /// the rest of the list cannot be refreshed.
    RevokeGrant { grant: String },
    /// Graceful shutdown; `EngineHandle::done` resolves when it has fully finished.
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChunkKind {
    Message,
    Thought,
}

/// Engine → UI.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Event {
    /// A prompt I sent was admitted, or a scheduled prompt (`scheduled`) reached the runtime.
    TurnStarted {
        conversation_id: String,
        /// The id this turn is saved under if it commits; `TurnFinished` carries the same id.
        turn_id: String,
        user_text: String,
        runtime: RuntimeKind,
        scheduled: bool,
        /// The title a new chat gets from this prompt.
        title: String,
    },
    ScheduledRunFailed {
        conversation_id: String,
        error: String,
    },
    /// Streaming text for the active turn, in wire order.
    Chunk {
        conversation_id: String,
        kind: ChunkKind,
        text: String,
    },
    ToolActivity {
        conversation_id: String,
        activity: ToolActivity,
    },
    /// Published only after the turn's commit transaction; the turn is in the store.
    TurnFinished {
        conversation_id: String,
        turn_id: String,
    },
    /// The turn was not recorded. `cancelled` is true when I stopped it.
    TurnFailed {
        conversation_id: String,
        error: String,
        cancelled: bool,
    },
    /// Conversations or turns changed (local or synced). A refresh signal only: views ask for
    /// the chat list and the open chat again with [`HistoryRequest`]s. Coalesced, so one signal
    /// may cover many records.
    StoreChanged,
    /// What [`Command::RevokeGrant`] did to one remembered permission. Shown by the trusted UI
    /// only. A failed write leaves the grant available for retry.
    GrantRevoked {
        grant: String,
        outcome: RevokeOutcome,
    },
    Log(LogLine),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivity {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub input: Option<serde_json::Value>,
    pub output: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------------------------
// Saved history
// ---------------------------------------------------------------------------------------------

/// Where the engine answers one [`HistoryRequest`]. `Err` is a message for the view; the details
/// go to the host log.
pub type Reply<T> = oneshot::Sender<Result<T, String>>;

/// UI → engine queries for saved chats and local permission history, sent on [`crate::engine::EngineHandle::history`] and
/// answered in order, off the UI thread. Not part of [`Command`]: it carries channel ends.
#[derive(Debug)]
pub enum HistoryRequest {
    /// Recent local permission decisions and outcomes, newest first.
    Permissions { reply: Reply<Vec<AuditView>> },
    /// Every saved chat, most recently updated first.
    List {
        reply: Reply<Vec<ConversationSummary>>,
    },
    /// One chat's title and visible turns. A chat not saved yet is not an error: it is empty.
    Open {
        conversation_id: String,
        reply: Reply<ConversationHistory>,
    },
}

/// One row of the chat list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    /// Latest of the chat's creation and its turns' completion.
    pub updated_at_ms: i64,
    /// Visible turns only.
    pub turn_count: u64,
}

/// A saved chat as the chat view shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationHistory {
    pub conversation_id: String,
    /// `None` until the chat's conversation record is saved.
    pub title: Option<String>,
    /// Visible turns in canonical order (`completed_at_ms`, then id).
    pub turns: Vec<ConversationTurn>,
}

/// One saved turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationTurn {
    pub id: String,
    /// Host ID of the host that ran it.
    pub origin: String,
    pub user_text: String,
    pub assistant_text: String,
    pub runtime: RuntimeKind,
    /// A schedule ran it, not a message I sent.
    pub scheduled: bool,
    pub tool_activity: Vec<ToolActivity>,
}

/// Runs of one schedule that came due while EVY was closed on every host, waiting for my
/// decision to run once now or skip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MissedSchedule {
    pub conversation_id: String,
    pub prompt: String,
    pub version: String,
    /// Oldest first, at most the configured listing limit.
    pub occurrences: Vec<Occurrence>,
    /// `occurrences` reached the listing limit: there may be more. The answer covers them too.
    pub capped: bool,
}

// ---------------------------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------------------------

/// Names one pending question. Issued by the engine; the UI only echoes it back.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ApprovalKey(pub String);

/// Something I selected when sending a prompt, with the facts the app verified for it. Shown
/// in `Debug` by label only.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSelection {
    /// The name shown to me.
    pub label: String,
    /// Verified host of the service.
    pub domain: Option<String>,
    /// Canonical identity of the exact item, when the selection is that specific.
    pub document: Option<String>,
    pub account: Option<String>,
    /// The exact payment terms of a selected offer.
    pub terms: Option<PromptTerms>,
}

impl fmt::Debug for PromptSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptSelection")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// Payment terms of a selected offer: a decimal amount, an ISO currency code and how often it
/// is charged (`once`, `weekly`, `monthly` or `yearly`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTerms {
    pub amount: String,
    pub currency: String,
    pub recurrence: String,
}

impl fmt::Debug for PromptTerms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptTerms").finish_non_exhaustive()
    }
}

/// The two questions EVY can ask: may it see something, and may it change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalKind {
    Access,
    Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalRisk {
    Low,
    Medium,
    High,
}

/// What I can answer. The engine maps it to one operation; runtime option IDs stay internal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerDecision {
    /// Allow this one operation.
    Approve,
    /// Allow it and remember the permission for this subject and kind. Never offered at high risk.
    Remember,
    /// Block this operation. The turn continues with whatever does not depend on it.
    Decline,
}

/// One button of a pending question, in display order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApprovalChoice {
    pub decision: OwnerDecision,
    /// A specific verb, e.g. "Send" or "Allow this read".
    pub label: String,
}

/// One labelled fact of the exact effect, e.g. recipient, message, attachment, payee or amount.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalFact {
    pub label: String,
    #[serde(skip)]
    pub value: String,
}

/// An unresolved question for me. Display data only: the reply handle, the raw request and the
/// evidence stay in the engine. The effect and details are left out of serialization and `Debug`,
/// so a debug dump or a log line never carries what a request would read or send.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalView {
    pub request: ApprovalKey,
    pub conversation_id: String,
    pub runtime: RuntimeKind,
    /// A schedule started the turn that asks.
    pub scheduled: bool,
    pub kind: ApprovalKind,
    pub risk: ApprovalRisk,
    /// The subject I would recognise, e.g. "email".
    pub category: String,
    /// What `OwnerDecision::Remember` would keep, in plain words; `None` when nothing may be kept.
    pub remembers: Option<String>,
    /// The question in everyday language.
    #[serde(skip)]
    pub question: String,
    /// Why EVY asks and what the answer covers.
    #[serde(skip)]
    pub explanation: String,
    /// The exact effect: who, what and how much.
    pub effect: Vec<ApprovalFact>,
    /// Runtime name, command or diff. Inert text, shown on demand.
    #[serde(skip)]
    pub details: String,
    /// `details` was shortened: the full effect cannot be shown, so approving is not offered.
    pub details_clipped: bool,
    pub choices: Vec<ApprovalChoice>,
    /// When the question expires unanswered (Unix ms).
    pub expires_at_ms: i64,
}

impl fmt::Debug for ApprovalFact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalFact")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ApprovalView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalView")
            .field("request", &self.request)
            .field("conversation_id", &self.conversation_id)
            .field("runtime", &self.runtime)
            .field("scheduled", &self.scheduled)
            .field("kind", &self.kind)
            .field("risk", &self.risk)
            .field("category", &self.category)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// A permission I asked EVY to remember on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GrantView {
    pub id: String,
    pub kind: ApprovalKind,
    pub category: String,
    /// The account or connection it applies to, in plain words.
    pub account: Option<String>,
    /// A narrower limit (a document, folder or site), in plain words.
    pub scope: Option<String>,
    pub granted_at_ms: i64,
    /// End of this grant’s lifetime (Unix ms). The store rechecks it at dispatch.
    pub expires_at_ms: i64,
}

/// What withdrawing one remembered permission did. A failed write is not a failed refresh:
/// [`Self::RefreshFailed`] means the withdrawal committed and the list could not be read afterwards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RevokeOutcome {
    /// It was in force and is withdrawn. Operations still waiting on it were invalidated in that
    /// same commit.
    Revoked,
    /// It was already gone.
    Absent,
    /// The withdrawal did not commit. The permission may still be in force.
    Failed { message: String },
    /// The withdrawal committed, then the list of permissions could not be read.
    RefreshFailed { message: String },
}

/// What became of one protected operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Requested,
    Allowed,
    Denied,
    Expired,
    Cancelled,
    Revoked,
    Dispatched,
    Completed,
    Failed,
    /// It may have happened: EVY could not confirm either way and will not try again by itself.
    Unknown,
}

/// One line of the local permission history. No recipients, amounts, addresses or content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditView {
    pub ts_ms: i64,
    pub kind: Option<ApprovalKind>,
    pub category: String,
    pub outcome: AuditOutcome,
    /// One plain sentence, e.g. "I declined an email action."
    pub summary: String,
    /// EVY's own classifier added this check; the decision table alone would not have asked.
    pub added_by_evy: bool,
}

// ---------------------------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub ts_ms: i64,
    pub level: LogLevel,
    /// Component, e.g. "engine", "acp", "pi", "hermes", "sync", "model", "store".
    pub source: String,
    pub message: String,
}

impl LogLine {
    pub fn new(level: LogLevel, source: impl Into<String>, message: impl Into<String>) -> Self {
        LogLine {
            ts_ms: now_ms(),
            level,
            source: source.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for LogLine {
    /// `2026-12-11T09:30:05.042Z info  engine: message` (the `logs/host.log` line format).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:<5} {}: {}",
            crate::record::format_utc_ms(self.ts_ms),
            self.level.as_str(),
            self.source,
            self.message
        )
    }
}

/// Cloneable sender of [`LogLine`]s. The engine drains the receiving end into `logs/host.log` and
/// `Event::Log`. Sending never blocks and never fails (lines are dropped if nobody listens).
#[derive(Clone, Default)]
pub struct LogSink {
    target: LogTarget,
}

#[derive(Clone, Default)]
enum LogTarget {
    #[default]
    Discard,
    Channel(mpsc::UnboundedSender<LogLine>),
    Stderr,
}

impl LogSink {
    pub fn new(tx: mpsc::UnboundedSender<LogLine>) -> Self {
        LogSink {
            target: LogTarget::Channel(tx),
        }
    }

    /// A sink plus its receiving end.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<LogLine>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (LogSink::new(tx), rx)
    }

    /// Drops every line.
    pub fn discard() -> Self {
        LogSink {
            target: LogTarget::Discard,
        }
    }

    /// Prints every line to stderr (handy in tests: `cargo test -- --nocapture`).
    pub fn stderr() -> Self {
        LogSink {
            target: LogTarget::Stderr,
        }
    }

    pub fn send(&self, line: LogLine) {
        match &self.target {
            LogTarget::Discard => {}
            LogTarget::Channel(tx) => {
                let _ = tx.send(line);
            }
            LogTarget::Stderr => eprintln!("{line}"),
        }
    }

    pub fn log(&self, level: LogLevel, source: impl Into<String>, message: impl Into<String>) {
        if !matches!(self.target, LogTarget::Discard) {
            self.send(LogLine::new(level, source, message));
        }
    }

    pub fn debug(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Debug, source, message);
    }

    pub fn info(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Info, source, message);
    }

    pub fn warn(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Warn, source, message);
    }

    pub fn error(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Error, source, message);
    }
}

impl fmt::Debug for LogSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let target = match self.target {
            LogTarget::Discard => "discard",
            LogTarget::Channel(_) => "channel",
            LogTarget::Stderr => "stderr",
        };
        write!(f, "LogSink({target})")
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------------------------

/// Position in the last scheduling comparison, before peer acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ScheduleRank {
    WaitingForPeers,
    NotEligible,
    Ranked {
        position: usize,
        eligible: usize,
        legacy: bool,
    },
}

/// Everything the header, status line and debug panel show. Published through
/// `tokio::sync::watch` on every change.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HostSnapshot {
    pub host_id: String,
    pub name: String,
    pub data_dir: PathBuf,
    pub app_version: String,
    /// Available even when this host cannot dispatch scheduled work.
    pub host_rank: Option<HostRankSample>,
    pub schedule_rank: ScheduleRank,
    pub selected_runtime: RuntimeKind,
    pub runtime: RuntimeStatus,
    pub model: ModelStatus,
    pub peers: Vec<PeerStatus>,
    /// origin host ID → last contiguous seq held locally.
    pub cursors: BTreeMap<String, u64>,
    pub counts: StoreCounts,
    pub switch: Option<SwitchStatus>,
    pub active_turn: Option<ActiveTurn>,
    pub missed_schedules: Vec<MissedSchedule>,
    /// Every unresolved permission question, oldest first, bounded by the configured limit. A
    /// watch receiver can skip updates, so each snapshot carries the whole list.
    pub pending_approvals: Vec<ApprovalView>,
    /// The permissions I asked EVY to remember on this host.
    pub grants: Vec<GrantView>,
    /// Whether EVY's local classifier is scoring each step beside the decision table.
    pub classifier: ClassifierStatus,
}

/// The local permission classifier, which can add a check to any native step and never remove
/// one. While it is not ready the decision table alone decides every step.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ClassifierStatus {
    /// Loading at host start.
    #[default]
    Starting,
    Ready,
    /// Why it could not start (for the log and diagnostics; not shown to the owner as is).
    Unavailable(String),
}

impl HostSnapshot {
    /// Initial snapshot before anything has started: runtime `Stopped`, model `Checking`, no peers.
    pub fn new(
        host_id: impl Into<String>,
        name: impl Into<String>,
        data_dir: impl Into<PathBuf>,
        selected_runtime: RuntimeKind,
    ) -> Self {
        HostSnapshot {
            host_id: host_id.into(),
            name: name.into(),
            data_dir: data_dir.into(),
            app_version: crate::APP_VERSION.to_string(),
            host_rank: None,
            schedule_rank: ScheduleRank::NotEligible,
            selected_runtime,
            runtime: RuntimeStatus::new(selected_runtime),
            model: ModelStatus::default(),
            peers: Vec::new(),
            cursors: BTreeMap::new(),
            counts: StoreCounts::default(),
            switch: None,
            active_turn: None,
            missed_schedules: Vec::new(),
            pending_approvals: Vec::new(),
            grants: Vec::new(),
            classifier: ClassifierStatus::default(),
        }
    }

    /// Whether the composer may send: runtime `Ready`, no switch draining, no active turn.
    pub fn can_send(&self) -> bool {
        self.runtime.state == RuntimeState::Ready && self.active_turn.is_none()
    }
}

impl Default for HostSnapshot {
    fn default() -> Self {
        let settings = Settings::defaults();
        HostSnapshot::new(
            "",
            settings.host().name(),
            PathBuf::new(),
            settings.host().runtime_fallback(),
        )
    }
}

/// The current runtime (the selected one, or the switch target while a switch starts it).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RuntimeStatus {
    pub kind: RuntimeKind,
    pub state: RuntimeState,
    /// Install folder, launch command, session cwd and pinned versions (from
    /// `RuntimeAdapter::describe`).
    pub description: Option<RuntimeDescription>,
    /// What the agent reported in `initialize` (name, version, protocol, capabilities).
    pub agent: Option<AgentInfo>,
    /// Native session of the active or last turn.
    pub session_id: Option<String>,
    /// Context window use from the last `usage_update`.
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
    /// Duration of the last completed turn.
    pub last_turn_ms: Option<u64>,
    /// Supervised restarts since the last successful start or `RestartRuntime`.
    pub restart_count: u32,
    pub started_at_ms: Option<i64>,
}

impl RuntimeStatus {
    pub fn new(kind: RuntimeKind) -> Self {
        RuntimeStatus {
            kind,
            state: RuntimeState::Stopped,
            description: None,
            agent: None,
            session_id: None,
            context_used: None,
            context_size: None,
            last_turn_ms: None,
            restart_count: 0,
            started_at_ms: None,
        }
    }
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        RuntimeStatus::new(Settings::defaults().host().runtime_fallback())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RuntimeState {
    #[default]
    Stopped,
    /// `step` is the latest `ProgressSink` report, e.g. "checking the Pi install…".
    Preparing {
        step: String,
    },
    Starting,
    Ready,
    Busy,
    /// A switch closed prompt admission and waits for the active turn to finish.
    Draining,
    Failed {
        error: String,
    },
}

/// The shared local Ollama service.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelStatus {
    /// e.g. `http://127.0.0.1:11434`.
    pub endpoint: String,
    pub state: ModelState,
    /// True when this host started `ollama serve` itself (it is never stopped by EVY).
    pub managed: bool,
    /// From `/api/version`.
    pub version: Option<String>,
    /// e.g. `qwen3.5:9b-mlx`.
    pub model: String,
    /// Whether the model is loaded (from `/api/ps`).
    pub loaded: bool,
    /// Runner reported by `/api/ps`, e.g. `mlx`.
    pub runner: Option<String>,
    /// Served context length reported by `/api/ps`.
    pub context_length: Option<u64>,
    /// The origin is the Ollama on this machine that EVY manages. Only there does EVY read what
    /// I ask for in each message; my words never go anywhere else for that.
    pub local: bool,
}

impl ModelStatus {
    /// Checking `model` at `origin`; nothing known yet.
    pub fn new(origin: &OllamaOrigin, model: impl Into<String>) -> Self {
        ModelStatus {
            endpoint: origin.base(),
            local: origin.management() == OllamaManagement::Local,
            state: ModelState::Checking,
            managed: false,
            version: None,
            model: model.into(),
            loaded: false,
            runner: None,
            context_length: None,
        }
    }

    /// The status a host on `settings` starts with.
    pub fn for_settings(settings: &Settings) -> Self {
        let model = settings.model();
        ModelStatus::new(model.ollama(), model.id())
    }

    /// Whether EVY can read what I ask for, so that my own words can spare me a question: the
    /// model is ready on this machine. Until then EVY may ask me more often.
    pub fn reads_requests(&self) -> bool {
        self.local && self.state == ModelState::Ready
    }
}

impl Default for ModelStatus {
    /// Packaged defaults.
    fn default() -> Self {
        ModelStatus::for_settings(&Settings::defaults())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ModelState {
    /// Looking for a running Ollama.
    #[default]
    Checking,
    /// Spawned `ollama serve`, waiting for `/api/version`.
    Starting,
    /// `POST /api/pull` in progress (`status` is Ollama's own status text).
    Pulling {
        status: String,
        completed: Option<u64>,
        total: Option<u64>,
    },
    Ready,
    /// e.g. "Ollama is not installed". The app still opens.
    Failed(String),
}

/// One allowlisted peer host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PeerStatus {
    /// Peer host ID (Iroh public key, hex).
    pub id: String,
    /// Peer's display name, if it told us in its `Hello`.
    pub name: Option<String>,
    pub state: PeerState,
    /// Selected network path while connected.
    pub path: Option<PeerPath>,
    pub last_sync_ms: Option<i64>,
    pub records_sent: u64,
    pub records_received: u64,
    pub last_error: Option<String>,
}

impl PeerStatus {
    pub fn new(id: impl Into<String>) -> Self {
        PeerStatus {
            id: id.into(),
            name: None,
            state: PeerState::Disconnected,
            path: None,
            last_sync_ms: None,
            records_sent: 0,
            records_received: 0,
            last_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PeerPath {
    pub kind: PeerPathKind,
    /// Remote socket address or relay URL.
    pub addr: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerPathKind {
    Direct,
    Relay,
}

/// A runtime switch in progress (or the last one that failed, until the next switch starts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SwitchStatus {
    pub from: RuntimeKind,
    pub to: RuntimeKind,
    pub step: SwitchStep,
    pub started_at_ms: i64,
    /// Set once a failed switch has ended, rollback included; `None` while it runs (also during
    /// `RollBack`).
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchStep {
    Prepare,
    Drain,
    Start,
    Commit,
    /// Restarting the previous runtime after a failed Start or Commit.
    RollBack,
}

/// The turn currently running on this host (at most one).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActiveTurn {
    pub conversation_id: String,
    pub runtime: RuntimeKind,
    pub user_text: String,
    pub started_at_ms: i64,
    /// `CancelTurn` was received and the engine is waiting for the runtime to stop.
    pub cancelling: bool,
    /// A schedule started this turn, not a message from me.
    pub scheduled: bool,
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `config/fixtures/host/api.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        log: LogCases,
        display: DisplayCase,
        snapshot: SnapshotCase,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LogCases {
        info: Entry,
        warn: Entry,
        discarded: Entry,
        unheard: Entry,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        source: String,
        message: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DisplayCase {
        ts_ms: i64,
        source: String,
        message: String,
        expect: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SnapshotCase {
        host_id: String,
        name: String,
        data_dir: String,
        /// An agent origin on another machine.
        remote_origin: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/api.json")).unwrap()
    });

    #[test]
    fn log_sink_channel_and_discard() {
        let log = &FX.log;
        let (sink, mut rx) = LogSink::channel();
        sink.info(&log.info.source, &log.info.message);
        #[expect(
            clippy::redundant_clone,
            reason = "a clone of the sink must feed the same channel"
        )]
        sink.clone().warn(&log.warn.source, &log.warn.message);
        LogSink::discard().error(&log.discarded.source, &log.discarded.message);
        let a = rx.try_recv().unwrap();
        assert_eq!(
            (a.level, a.source.as_str(), a.message.as_str()),
            (
                LogLevel::Info,
                log.info.source.as_str(),
                log.info.message.as_str()
            )
        );
        assert_eq!(rx.try_recv().unwrap().level, LogLevel::Warn);
        assert!(rx.try_recv().is_err());
        drop(rx);
        sink.info(&log.unheard.source, &log.unheard.message);
    }

    #[test]
    fn log_line_display() {
        let case = &FX.display;
        let line = LogLine {
            ts_ms: case.ts_ms,
            level: LogLevel::Info,
            source: case.source.clone(),
            message: case.message.clone(),
        };
        assert_eq!(line.to_string(), case.expect);
    }

    #[test]
    fn snapshot_defaults() {
        let case = &FX.snapshot;
        let s = HostSnapshot::new(
            case.host_id.as_str(),
            case.name.as_str(),
            case.data_dir.as_str(),
            RuntimeKind::Hermes,
        );
        assert_eq!(s.runtime.kind, RuntimeKind::Hermes);
        assert_eq!(s.runtime.state, RuntimeState::Stopped);
        assert_eq!(s.model.model, Settings::defaults().model().id());
        assert_eq!(s.model.state, ModelState::Checking);
        assert!(!s.can_send());
        assert_eq!(s.app_version, crate::APP_VERSION);
        // The snapshot serializes (debug dumps).
        serde_json::to_string(&s).unwrap();
    }

    /// The model status says whether EVY can read what I ask for: only once the model is ready
    /// on this machine, never with a model elsewhere.
    #[test]
    fn model_status_reads_requests_only_when_ready_on_this_machine() {
        let mut local = ModelStatus::default();
        assert!(local.local);
        assert!(!local.reads_requests(), "still checking");
        local.state = ModelState::Ready;
        assert!(local.reads_requests());
        for waiting in [ModelState::Starting, ModelState::Failed(String::new())] {
            local.state = waiting;
            assert!(!local.reads_requests());
        }
        let origin = crate::config::endpoints::parse_ollama_origin(
            &FX.snapshot.name,
            &FX.snapshot.remote_origin,
        )
        .unwrap();
        let remote = ModelStatus {
            state: ModelState::Ready,
            ..ModelStatus::new(&origin, Settings::defaults().model().id())
        };
        assert!(!remote.local);
        assert!(!remote.reads_requests());
    }
}
