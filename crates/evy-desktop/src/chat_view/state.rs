//! What the chat keeps between draws for its transcript and its permissions panel, which
//! `transcript`, `reply` and `permissions` draw.

use std::collections::{HashMap, HashSet};

use evy_contracts::messages::EvyMessage;
use evy_contracts::record::SteeringMessage;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{AuditView, ToolView};
use gpui::{ScrollHandle, SharedString, Task};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Mine {
        key: SharedString,
        text: SharedString,
        scheduled: bool,
        /// Set while it waits for EVY to finish what it is doing.
        waiting: Option<Waiting>,
    },
    /// A stored reply. `from` is the origin host's name when it came from another host.
    Reply {
        key: SharedString,
        text: SharedString,
        runtime: RuntimeKind,
        from: Option<SharedString>,
        tools: Vec<ToolView>,
        /// A message of mine that its turn took is below, then more of the reply.
        carries_on: bool,
    },
    /// A reply that is not stored. `replying` is false while its task is paused, and once it stopped
    /// or failed (the partial text stays, without the in-progress tag).
    Streaming {
        key: SharedString,
        text: SharedString,
        runtime: RuntimeKind,
        thinking: bool,
        replying: bool,
        tools: Vec<ToolView>,
        /// As for a stored reply.
        carries_on: bool,
    },
    /// What EVY says or asks.
    Message(EvyMessage),
    /// Why a reply ended (not stored).
    Notice { text: SharedString, error: bool },
}

/// What the mark under a waiting message needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub message_id: SharedString,
    /// What it waits for.
    pub mark: SharedString,
    /// Why it cannot join the reply in progress, on the first such message only.
    pub note: Option<SharedString>,
}

/// The reply in progress. Once it ended, its saved copy is still to be read.
#[derive(Debug)]
pub(super) struct ActiveReply {
    pub(super) conversation_id: String,
    /// The id the engine saves this turn under; its stored copy replaces the stream.
    pub(super) turn_id: String,
    /// The message that started it. `None` for a scheduled turn.
    pub(super) message_id: Option<String>,
    pub(super) started_at_ms: i64,
    pub(super) user_text: String,
    /// The title the engine derived for a new chat from this prompt.
    pub(super) title: String,
    pub(super) runtime: RuntimeKind,
    pub(super) text: String,
    pub(super) thinking: bool,
    pub(super) scheduled: bool,
    pub(super) tools: Vec<ToolView>,
    /// The messages of mine the turn took, in order.
    pub(super) steering: Vec<SteeringMessage>,
}

/// A reply that failed or was stopped, so it is not stored.
#[derive(Debug)]
pub(super) struct EndedReply {
    pub(super) reply: ActiveReply,
    pub(super) error: String,
    /// It was stopped: `error` is not shown.
    pub(super) cancelled: bool,
    /// A message of EVY in the chat says `error`.
    pub(super) said: bool,
    /// The turn that followed it in its chat, once there is one.
    pub(super) before: Option<String>,
}

/// The list behind the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PartsList {
    Closed,
    Open,
}

#[derive(Debug, Default)]
pub(super) struct Permissions {
    pub(super) panel_open: bool,
    pub(super) panel_scroll: ScrollHandle,
    /// Grants whose withdrawal has not been answered yet. A second click sends nothing.
    /// Cleared when `Event::GrantRevoked` arrives, and dropped if a snapshot comes without them.
    pub(super) revoking: HashSet<String>,
    /// A failed withdrawal can be retried on the same row.
    pub(super) revoke_error: HashMap<String, String>,
    /// A successful withdrawal can remove the row before its refresh warning arrives.
    pub(super) refresh_error: Option<String>,
    /// A panel command did not reach EVY.
    pub(super) panel_failure: bool,
    /// The last permission history a current read returned, newest first. Absent until a read
    /// succeeds. A failed read is [`Self::history_error`], not an empty list.
    pub(super) history: Option<Vec<AuditView>>,
    /// The read in flight failed. Not "nothing has happened".
    pub(super) history_error: Option<String>,
    /// Bumped for each read and when the panel closes, so an older reply is dropped.
    pub(super) history_generation: u64,
    /// Drop the receiver when the panel closes or a newer read replaces it.
    pub(super) history_read: Option<Task<()>>,
}
