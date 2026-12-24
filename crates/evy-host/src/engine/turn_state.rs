//! Where a turn is, how it ends and the schedule occurrence it runs: the facts of a turn that
//! `turn`, `scheduler` and `supervise` share.

use evy_contracts::record::SteeringMessage;
use evy_contracts::schedule::Occurrence;
use tokio::time::Instant;

use crate::acp::PromptStream;
use crate::api::WaitingPrompt;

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
    /// Me too, and the agent runs it already.
    Held(HeldPrompt),
    Schedule(ScheduledTurn),
}

impl Origin {
    pub(super) fn message_id(&self) -> Option<&str> {
        match self {
            Origin::Owner { message_id } => Some(message_id),
            Origin::Held(held) => Some(&held.prompt.message_id),
            Origin::Schedule(_) => None,
        }
    }
}

/// A message the agent kept instead of taking it into the running turn. It runs it by itself once
/// that turn ends, so it must not be sent again.
pub(super) struct HeldPrompt {
    pub(super) prompt: WaitingPrompt,
    pub(super) session_id: String,
    pub(super) conn_id: u64,
    pub(super) stream: PromptStream,
    pub(super) untold: Untold,
}

/// What the turn of a held message has until I am told of it, which is once the agent shows that it
/// runs the message ([`Core::tell_held`](super::Core::tell_held)).
pub(super) struct Untold {
    pub(super) sent_to: SentTo,
    /// I took the message back: its turn is stopped, and I am never told of it.
    pub(super) withdrawn: bool,
}

/// The turn that a held message was sent to steer.
#[derive(Clone)]
pub(super) struct SentTo {
    pub(super) turn_id: String,
    /// The message as part of that turn, at the end of its reply: it may have had it after all
    /// ([`TurnOutcome::TakenBefore`](crate::acp::TurnOutcome::TakenBefore)).
    pub(super) message: SteeringMessage,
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
