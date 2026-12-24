//! What the chat keeps between draws for its transcript and its permissions panel, which
//! `transcript`, `reply` and `permissions` draw.

use std::collections::{HashMap, HashSet};

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{AuditView, ToolView};
use gpui::{ScrollHandle, SharedString, Task};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Mine {
        key: SharedString,
        text: SharedString,
        scheduled: bool,
        /// The message id, while it waits for EVY to finish what it is doing.
        waiting: Option<SharedString>,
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
    /// A reply that is not stored. `replying` is false once it stopped or failed (the partial text
    /// stays, without the in-progress tag).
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
    /// Why a reply ended (not stored).
    Notice { text: SharedString, error: bool },
}

/// The reply to the turn that started last, until its saved copy is read or the next turn starts.
#[derive(Debug)]
pub(super) struct ActiveReply {
    pub(super) conversation_id: String,
    /// The id the engine saves this turn under; its stored copy replaces the stream.
    pub(super) turn_id: String,
    pub(super) user_text: String,
    /// The title the engine derived for a new chat from this prompt.
    pub(super) title: String,
    pub(super) runtime: RuntimeKind,
    pub(super) text: String,
    pub(super) thinking: bool,
    /// Set by `TurnFailed`: why the reply ended without being stored.
    pub(super) failure: Option<(String, bool)>,
    pub(super) scheduled: bool,
    pub(super) tools: Vec<ToolView>,
}

/// A reply that failed or was stopped, and that another turn followed.
#[derive(Debug)]
pub(super) struct EndedReply {
    pub(super) reply: ActiveReply,
    /// The turn that followed it in its chat, once there is one.
    pub(super) before: Option<String>,
}

/// A message of mine that a turn took.
#[derive(Debug)]
pub(super) struct Steered {
    pub(super) message_id: String,
    pub(super) turn_id: String,
    pub(super) text: String,
    pub(super) at: Cut,
}

/// A place in a reply: the bytes of text and the number of tool calls above it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cut {
    pub(super) text: usize,
    pub(super) tools: usize,
}

impl Cut {
    pub(super) const START: Cut = Cut { text: 0, tools: 0 };
    pub(super) const END: Cut = Cut {
        text: usize::MAX,
        tools: usize::MAX,
    };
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
