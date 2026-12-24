//! What the chat keeps between draws for its transcript and its permissions panel, which
//! `transcript` and `permissions` draw.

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
    },
    /// The reply being streamed for the active turn. `replying` is false once it stopped or
    /// failed (the partial text stays, without the in-progress tag).
    Streaming {
        text: SharedString,
        runtime: RuntimeKind,
        thinking: bool,
        replying: bool,
        tools: Vec<ToolView>,
    },
    /// Something went wrong with the active turn (not stored).
    Notice { text: SharedString, error: bool },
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
