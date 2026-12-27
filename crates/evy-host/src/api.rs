//! The UI contract: commands into the engine, events out of it, the published [`HostSnapshot`],
//! [`HistoryRequest`]s for saved chats and permission history.
//!
//! The desktop's views talk to the engine only through these types and an
//! [`crate::engine::EngineHandle`] made of channel ends, so view tests can drive them with a fake
//! engine.

pub mod model;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use evy_contracts::APP_VERSION;
use evy_contracts::installs::{self, ToolAction};
use evy_contracts::messages::EvyMessage;
use evy_contracts::model_failure::ModelFailure;
use evy_contracts::parts::{Blocked, PartId, PartStatus, REPAIR_TEXT, StandIn};
use evy_contracts::record::{SteeringMessage, ToolActivity};
use evy_contracts::runtime_names::{Feature, Features, ModelBinding, RuntimeKind};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::acp::AgentInfo;
use crate::channel;
use crate::config::Settings;
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::fresh::new_id;
use crate::host_rank::HostRankSample;
use crate::log::LogLine;
use crate::runtime::RuntimeDescription;
use model::{ModelPair, ModelUse};

/// Where the app sends its [`Command`]s. The engine runs while a clone is left.
#[derive(Clone, Debug)]
pub struct Commands(mpsc::UnboundedSender<Command>);

impl Commands {
    pub fn new(engine: mpsc::UnboundedSender<Command>) -> Commands {
        Commands(engine)
    }

    /// Sends `command`, for a caller that shows when the engine did not take it.
    pub fn send(&self, command: Command) -> Result<(), mpsc::error::SendError<Command>> {
        self.0.send(command)
    }

    /// Sends `command`, unless the engine stopped: a stopped engine takes none, and the app learns
    /// that it stopped when its events end.
    pub fn tell(&self, command: Command) {
        channel::tell(&self.0, command);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// A message of mine. It starts a turn, or waits in [`HostSnapshot::waiting`] while one runs.
    /// A conversation that is not saved yet is new.
    SendPrompt(WaitingPrompt),
    /// Take a message out of the line. Ignored once it has left it or the agent has it.
    WithdrawWaiting {
        message_id: String,
    },
    CancelTurn,
    /// Hot-swap the runtime. A no-op if it is already selected; refused while EVY gets ready, updates
    /// a tool, runs another switch or closes, and while a task is paused: [`HostSnapshot::no_switch`].
    SwitchRuntime(RuntimeKind),
    /// Restart the current runtime and reset the supervision backoff counter.
    RestartRuntime,
    /// Put EVY's model in the profiles of both agents, and start the running one again on it. Refused
    /// for the reason in [`ModelUse::no_change`].
    UseEvysModel,
    /// List the models of the server at `address`: [`ModelUse::listed`].
    ListModels {
        address: String,
    },
    /// Check a pair, and use it in EVY and both agents when it works: [`ModelUse::change`]. Refused for
    /// the reason in [`ModelUse::no_pair_change`].
    ChangeModel(ModelPair),
    /// End the install that [`HostSnapshot::installing`] tells of. EVY does not start it again until I say
    /// so. Ignored when there is none.
    StopInstall,
    /// Look at the tools of [`HostSnapshot::tools`] and look up their latest versions, then update
    /// those EVY can update, as its own check does.
    CheckTools,
    /// Run the full check of a part again. Answered with [`Event::PartChecked`], unless the part is
    /// not required now.
    CheckPart(PartId),
    /// Do one of [`ToolView::actions`] with the tool of that name, an update also to a version whose
    /// update failed. One EVY cannot do is not done, and [`ToolView::failure`] says why a removal is
    /// not.
    ///
    /// [`ToolView::actions`]: installs::ToolView::actions
    /// [`ToolView::failure`]: installs::ToolView::failure
    ChangeTool {
        tool: String,
        action: ToolAction,
    },
    /// Allowlist a peer host ID (saved in settings) and start syncing with it.
    AddPeer(String),
    /// Remove a peer from the allowlist and close its connection.
    RemovePeer(String),
    /// Press the button `choice` of a message, drawn when it was at `revision`. Ignored when the
    /// message is closed, has changed since or has no such button.
    AnswerMessage {
        message: String,
        revision: u64,
        choice: String,
    },
    /// My answer to one pending permission question. Stale or unknown keys are ignored.
    ResolvePermission {
        request: ApprovalKey,
        decision: OwnerDecision,
    },
    /// Withdraw a permission I asked EVY to remember. Takes effect before the next access.
    /// Answered with [`Event::GrantRevoked`]: a confirmed withdrawal removes the grant even if
    /// the rest of the list cannot be refreshed.
    RevokeGrant {
        grant: String,
    },
    /// Graceful shutdown; `EngineHandle::done` resolves when it has fully finished.
    Shutdown,
}

/// What the window asks of the task that starts EVY (`Engine::starter`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartRequest {
    /// The first try, and every one after a failure. Not taken while EVY opens or runs.
    Start,
    /// [`Self::Start`], after the files of this store were moved aside, so that a new one is created. A
    /// new chat history also makes this computer a new one to my others.
    StartFresh(StoreName),
    /// [`Self::Start`], with this agent instead of the saved one.
    ChooseAgent(RuntimeKind),
    /// Taken at any time. An empty text removes the draft.
    SaveDraft(Draft),
}

/// A database EVY keeps in its data folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreName {
    Chat,
    Permissions,
}

impl StoreName {
    pub fn part(self) -> StartPart {
        match self {
            StoreName::Chat => StartPart::ChatStore,
            StoreName::Permissions => StartPart::PermissionStore,
        }
    }
}

impl StartPart {
    /// The store it is, if it is one.
    pub fn store(self) -> Option<StoreName> {
        [StoreName::Chat, StoreName::Permissions]
            .into_iter()
            .find(|store| store.part() == self)
    }
}

/// Something I wrote that EVY has not taken. It is kept in the data folder, outside the stores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    /// `None`: a new chat.
    pub conversation: Option<String>,
    /// `None`: the text in the box. Else the id of a message I sent, until EVY takes it.
    pub id: Option<String>,
    pub text: String,
}

impl Draft {
    /// Whether both are the same place for a text, so that the later one replaces the other.
    pub fn same_place(&self, other: &Draft) -> bool {
        self.conversation == other.conversation && self.id == other.id
    }
}

/// Why EVY did not start, or stopped while it ran: the part that failed, its file when it has one, and
/// the error as it was raised.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StartFailure {
    pub part: StartPart,
    pub path: Option<PathBuf>,
    /// What the app says it with, when the part alone does not tell.
    pub cause: Option<StartCause>,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartCause {
    /// The saved agent choice is this, which names no agent.
    UnknownAgent(String),
    /// There is no home folder to keep EVY's data in, and no other folder was named.
    NoHomeFolder,
}

impl StartFailure {
    /// `error` with its causes, about `part`, which has no file.
    pub fn new(part: StartPart, error: &anyhow::Error) -> StartFailure {
        StartFailure {
            part,
            path: None,
            cause: None,
            error: format!("{error:#}"),
        }
    }

    /// [`Self::new`] for a part whose file is `path`.
    pub fn at(part: StartPart, path: &Path, error: &anyhow::Error) -> StartFailure {
        StartFailure {
            path: Some(path.to_owned()),
            ..StartFailure::new(part, error)
        }
    }

    #[must_use]
    pub fn because(self, cause: StartCause) -> StartFailure {
        StartFailure {
            cause: Some(cause),
            ..self
        }
    }
}

impl fmt::Display for StartFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for StartFailure {}

/// What EVY opens as it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartPart {
    Settings,
    /// The folder EVY keeps its files in.
    DataFolder,
    /// Another EVY runs on this data folder.
    InUse,
    ChatStore,
    PermissionStore,
    /// The saved runtime selection names no runtime.
    AgentChoice,
    Sync,
    /// Anything else of the host.
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChunkKind {
    Message,
    Thought,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Event {
    /// The full check [`Command::CheckPart`] asked for ended.
    PartChecked(PartStatus),
    /// A prompt I sent was admitted, or a scheduled prompt (`scheduled`) reached the runtime.
    TurnStarted {
        conversation_id: String,
        /// The id this turn is saved under if it commits; `TurnFinished` carries the same id.
        turn_id: String,
        /// The message that starts it. `None` for a scheduled prompt.
        message_id: Option<String>,
        user_text: String,
        runtime: RuntimeKind,
        scheduled: bool,
        started_at_ms: i64,
        /// The title a new chat gets from this prompt.
        title: String,
    },
    /// The running turn took this waiting message, which stands in its reply where `message` says.
    PromptSteered {
        message_id: String,
        turn_id: String,
        message: SteeringMessage,
    },
    /// EVY did not take this message. The turn that runs, if any, is not affected.
    PromptRefused {
        message_id: String,
        conversation_id: String,
        text: String,
        reason: PromptRefusal,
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
        activity: ToolView,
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
        /// A message of EVY in the chat says `error`, so the reply does not.
        said: bool,
        cancelled: bool,
        /// All I asked for in it, when EVY could not read it or nothing is wrong with EVY: I can send it
        /// again, or word it another way.
        returned: Option<String>,
    },
    /// EVY said something in a chat, or changed what it said.
    MessageChanged(EvyMessage),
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

/// Why EVY did not take a message. The log has the details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptRefusal {
    /// `limit` messages wait already (`engine.max_waiting`).
    LineFull { limit: usize },
    /// Its text is over `limit` bytes (`engine.max_message_bytes`): too long to check what it asks
    /// for.
    TooLong { limit: usize },
    /// It could not be saved.
    NotSaved,
}

/// A tool call as the chat shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolView {
    pub id: String,
    pub title: Option<String>,
    pub status: ToolStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Queued,
    Running,
    Completed,
    Failed,
}

impl ToolStatus {
    fn of(activity: &ToolActivity) -> Self {
        match activity.status.as_deref() {
            Some("completed") => ToolStatus::Completed,
            Some("failed") => ToolStatus::Failed,
            Some("pending") => ToolStatus::Queued,
            _ => ToolStatus::Running,
        }
    }
}

impl From<ToolActivity> for ToolView {
    fn from(activity: ToolActivity) -> Self {
        ToolView {
            status: ToolStatus::of(&activity),
            id: activity.id,
            title: activity.title,
        }
    }
}

impl From<&ToolActivity> for ToolView {
    fn from(activity: &ToolActivity) -> Self {
        ToolView {
            status: ToolStatus::of(activity),
            id: activity.id.clone(),
            title: activity.title.clone(),
        }
    }
}

/// Where the engine answers one [`HistoryRequest`]. `Err` is a message for the view; the details
/// go to the host log.
pub type Reply<T> = oneshot::Sender<Result<T, String>>;

/// UI → engine queries for saved chats and local permission history, sent on [`crate::engine::EngineHandle::history`] and
/// answered in order, off the UI thread. Not part of [`Command`]: it carries channel ends.
#[derive(Debug)]
pub enum HistoryRequest {
    /// Recent local permission decisions and outcomes, newest first.
    Permissions { reply: Reply<Vec<AuditView>> },
    /// Every saved chat and every one EVY wrote in, most recently updated first.
    List {
        reply: Reply<Vec<ConversationSummary>>,
    },
    /// One chat's title and visible turns. A chat not saved yet is not an error: it is empty.
    Open {
        conversation_id: String,
        reply: Reply<ConversationHistory>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    /// Latest of the chat's creation and its turns' completion.
    pub updated_at_ms: i64,
    /// Visible turns only.
    pub turn_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationHistory {
    pub conversation_id: String,
    /// `None` until the chat's conversation record is saved.
    pub title: Option<String>,
    /// Visible turns in canonical order (`completed_at_ms`, then id).
    pub turns: Vec<ConversationTurn>,
    /// What EVY said and asked in it, oldest first.
    pub messages: Vec<EvyMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationTurn {
    pub id: String,
    /// Host ID of the host that ran it.
    pub origin: String,
    pub started_at_ms: i64,
    pub user_text: String,
    pub assistant_text: String,
    pub runtime: RuntimeKind,
    pub scheduled: bool,
    pub tool_activity: Vec<ToolView>,
    /// What I added while it ran, in order.
    pub steering: Vec<SteeringMessage>,
}

/// Names one pending question. Issued by the engine; the UI only echoes it back.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ApprovalKey(pub String);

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
    Approve,
    /// Allow it and remember the permission for this subject and kind. Never offered at high risk.
    Remember,
    /// Block this operation. The turn continues with whatever does not depend on it.
    Decline,
}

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
    pub scheduled: bool,
    pub kind: ApprovalKind,
    pub risk: ApprovalRisk,
    /// The subject I would recognise, e.g. "email".
    pub category: String,
    /// What `OwnerDecision::Remember` would keep, in plain words; `None` when nothing may be kept.
    pub remembers: Option<String>,
    #[serde(skip)]
    pub question: String,
    #[serde(skip)]
    pub explanation: String,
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
    /// It was in force and is withdrawn. A step that still relies on it is refused at dispatch.
    Revoked,
    Absent,
    /// The withdrawal did not commit. The permission may still be in force.
    Failed {
        message: String,
    },
    RefreshFailed {
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Requested,
    Allowed,
    Denied,
    /// The owner withdrew a saved permission.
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

/// Position in the last scheduling comparison, before peer acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ScheduleRank {
    WaitingForPeers,
    NotEligible,
    Ranked { position: usize, eligible: usize },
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
    /// The agent I chose.
    pub selected_runtime: RuntimeKind,
    /// The agent EVY uses instead, while mine does not work.
    pub standing_in: Option<StandIn>,
    pub runtime: RuntimeStatus,
    pub model: ModelStatus,
    /// Which model the agents use, next to EVY's.
    pub model_use: ModelUse,
    pub peers: Vec<PeerStatus>,
    /// origin host ID → last contiguous seq held locally.
    pub cursors: BTreeMap<String, u64>,
    pub counts: StoreCounts,
    pub switch: Option<SwitchStatus>,
    /// The turn [`Event::TurnStarted`] told of, or a scheduled one that is being prepared.
    pub active_turn: Option<ActiveTurn>,
    /// The parts EVY needs now, in the order of `config/parts.json`.
    pub parts: Vec<PartStatus>,
    /// What an installer does while an agent is made ready, e.g. "installing Hermes: checking it".
    /// [`Command::StopInstall`] ends it.
    pub installing: Option<String>,
    /// Why nothing goes out to an agent. A message I send meanwhile waits.
    pub blocked: Option<Blocked>,
    /// Why [`Command::SwitchRuntime`] is refused now, in the words I read. `None`: it is not.
    pub no_switch: Option<String>,
    /// The messages that wait for a turn, the next one to run first.
    pub waiting: Vec<WaitingPrompt>,
    /// The open messages of every conversation, oldest first.
    pub messages: Vec<EvyMessage>,
    /// Every unresolved permission question, oldest first, bounded by the configured limit. A
    /// watch receiver can skip updates, so each snapshot carries the whole list.
    pub pending_approvals: Vec<ApprovalView>,
    pub grants: Vec<GrantView>,
    pub classifier: ClassifierStatus,
    /// The tools of `config/dependencies.json` on this computer, each after those it needs.
    pub tools: Vec<installs::ToolView>,
    /// What the version found of each runtime has. Empty until the runtime was prepared.
    pub features: BTreeMap<RuntimeKind, Features>,
}

/// The local permission classifier, which can add a check to any native step and never remove
/// one. No native step runs before it is ready, nor once it failed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ClassifierStatus {
    #[default]
    Starting,
    Ready,
    /// Why it did not start, or that it failed to score a step twice, and what I can do. The app shows
    /// it.
    Failed(String),
}

impl HostSnapshot {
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
            app_version: APP_VERSION.to_string(),
            host_rank: None,
            schedule_rank: ScheduleRank::NotEligible,
            selected_runtime,
            standing_in: None,
            runtime: RuntimeStatus::new(selected_runtime),
            model: ModelStatus::default(),
            model_use: ModelUse::default(),
            peers: Vec::new(),
            cursors: BTreeMap::new(),
            counts: StoreCounts::default(),
            switch: None,
            active_turn: None,
            parts: Vec::new(),
            installing: None,
            blocked: Some(Blocked::GettingReady { parts: Vec::new() }),
            no_switch: Some(REPAIR_TEXT.no_switch.getting_ready.clone()),
            waiting: Vec::new(),
            messages: Vec::new(),
            pending_approvals: Vec::new(),
            grants: Vec::new(),
            classifier: ClassifierStatus::default(),
            tools: Vec::new(),
            features: BTreeMap::new(),
        }
    }

    /// Whether EVY uses `feature` of `runtime`, as its version was last found.
    pub fn has(&self, runtime: RuntimeKind, feature: Feature) -> bool {
        (self.features.get(&runtime)).is_some_and(|features| features.has(feature))
    }
}

/// A model the agent runs that is not EVY's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OtherModel {
    pub agents: ModelBinding,
    /// What EVY's settings say.
    pub evys: ModelBinding,
}

/// The current runtime (the selected one, or the switch target while a switch starts it).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RuntimeStatus {
    pub kind: RuntimeKind,
    pub state: RuntimeState,
    /// Program, launch command, session cwd and versions (from
    /// `RuntimeAdapter::describe`).
    pub description: Option<RuntimeDescription>,
    /// What the agent reported in `initialize` (name, version, protocol, capabilities).
    pub agent: Option<AgentInfo>,
    /// Set when the agent's profile names another model than EVY's settings.
    pub other_model: Option<OtherModel>,
    /// Native session of the active or last turn.
    pub session_id: Option<String>,
    /// Context window use from the last `usage_update`.
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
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
            other_model: None,
            session_id: None,
            context_used: None,
            context_size: None,
            last_turn_ms: None,
            restart_count: 0,
            started_at_ms: None,
        }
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

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelStatus {
    /// e.g. `http://127.0.0.1:11434`.
    pub endpoint: String,
    pub state: ModelState,
    /// True when this host started `ollama serve` itself (EVY stops it only to update it).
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
    /// The server is on this computer: EVY installs it, starts it and downloads into it. It changes
    /// nothing on another computer.
    pub local: bool,
}

impl ModelStatus {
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

    pub fn for_settings(settings: &Settings) -> Self {
        let model = settings.model();
        ModelStatus::new(model.ollama(), model.id())
    }
}

impl Default for ModelStatus {
    fn default() -> Self {
        ModelStatus::for_settings(&Settings::defaults())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ModelState {
    #[default]
    Checking,
    /// Ollama is nowhere on this computer, and its official installer runs. `step` is what it does
    /// now, e.g. "downloading".
    Installing {
        step: String,
    },
    /// Its program is updated: nothing answers until that is done.
    Updating {
        step: String,
    },
    /// Spawned `ollama serve`, waiting for `/api/version`.
    Starting,
    /// `POST /api/pull` in progress (`status` is Ollama's own status text).
    Pulling {
        status: String,
        completed: Option<u64>,
        total: Option<u64>,
    },
    Ready,
    /// The app still opens.
    Failed(ModelFailure),
}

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
    /// EVY switches by itself, and the agent I chose stays my choice.
    pub keeps_choice: bool,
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
    /// The message that started it. `None` for a scheduled turn.
    pub message_id: Option<String>,
    pub runtime: RuntimeKind,
    pub user_text: String,
    pub started_at_ms: i64,
    pub stage: TurnStage,
    /// `CancelTurn` was received and the engine is waiting for the runtime to stop.
    pub cancelling: bool,
    pub scheduled: bool,
}

/// How far a turn has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStage {
    /// It has my message, and the agent does not yet.
    Preparing,
    /// The prompt went to the agent.
    Sent,
    /// Nothing of it runs until the part it waits for works and I answered what EVY asked about its
    /// steps. It then goes on by itself.
    Paused,
}

/// A message I send. While EVY is working it waits, until its turn starts or the running one takes
/// it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingPrompt {
    pub message_id: String,
    pub conversation_id: String,
    pub text: String,
}

impl WaitingPrompt {
    /// `text` in `conversation_id`, or in a new conversation, under a fresh message id.
    pub fn new(conversation_id: Option<String>, text: String) -> WaitingPrompt {
        WaitingPrompt {
            message_id: new_id(),
            conversation_id: conversation_id.unwrap_or_else(new_id),
            text,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StoreCounts {
    pub conversations: u64,
    pub turns: u64,
    pub records: u64,
    pub runtime_sessions: u64,
}
