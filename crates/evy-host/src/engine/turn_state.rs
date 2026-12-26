//! Where a turn is, how it ends and the schedule occurrence it runs: the facts of a turn that
//! `turn`, `scheduler` and `supervise` share.

use evy_contracts::schedule::Occurrence;
use tokio::time::Instant;

use crate::acp::PromptStream;

/// What a tool call of another turn, or of one that ends, is told.
pub(super) const TURN_GONE: &str = "The turn that requested this tool is no longer active.";

/// A task off the loop that is cancelled when this is dropped: when the turn it works for is
/// retired, including on early exits.
pub(super) struct AbortOnDrop(pub(super) tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Where a prompt comes from.
pub(super) enum Origin {
    /// Me, under the id the app gave the message.
    Owner {
        message_id: String,
    },
    Schedule(ScheduledTurn),
}

impl Origin {
    pub(super) fn message_id(&self) -> Option<&str> {
        match self {
            Origin::Owner { message_id } => Some(message_id),
            Origin::Schedule(_) => None,
        }
    }
}

pub(super) enum TurnPhase {
    Session {
        op: u64,
    },
    /// The session is ready; its hook has not attached on this launch yet.
    /// A hook that does not attach by the deadline (`approvals.attach_wait_ms`) stops the runtime.
    Attaching {
        session_id: String,
        deadline: Instant,
    },
    Streaming {
        session_id: String,
        stream: PromptStream,
    },
}

pub(super) enum TurnEnd {
    Committed { turn_id: String },
    Failed { error: String, cancelled: bool },
}

pub(super) struct ScheduledTurn {
    pub(super) occurrence: Occurrence,
    pub(super) version: String,
    /// Older due occurrences this run stands in for. They are skipped when it is claimed.
    pub(super) superseded: Vec<Occurrence>,
    /// The dispatch is recorded and the prompt is going to the runtime.
    pub(super) claimed: bool,
}
