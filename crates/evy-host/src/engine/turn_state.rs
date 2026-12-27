//! Where a turn is, how it ends and the schedule occurrence it runs: the facts of a turn that
//! `turn`, `scheduler` and `supervise` share.

use evy_contracts::parts::PartId;
use evy_contracts::schedule::Occurrence;
use tokio::time::Instant;
use tokio_util::sync::DropGuard;

use crate::acp::PromptStream;

/// A task off the loop that is cancelled when this is dropped: when the turn it works for is
/// retired, including on early exits.
pub(super) struct AbortOnDrop(pub(super) tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) enum TurnPhase {
    Session {
        op: u64,
        /// Dropped with the phase: the job then writes nothing more.
        _open: DropGuard,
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
    /// Nothing of this turn can run: it has no agent. It goes on once what it waits for is there.
    Paused {
        resume: Resume,
        cause: PauseCause,
        /// How the turn would end, while the parts are checked to tell whether one is to blame.
        then: Option<TurnEnd>,
    },
}

/// How a paused turn goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Resume {
    /// The agent never got my message, or its chat is not to be used: a chat is opened and gets it.
    Send,
    /// The agent got it. `session_id` holds what it did so far.
    Continue { session_id: String },
    /// The agent has another model since, which knows nothing of its chat: the task starts again.
    Again,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PauseCause {
    /// A part the turn depends on is not ready.
    Part(PartId),
    /// A fix was asked for from a hook check, for something that fails no part.
    Fix(FixRequest),
    /// The turn would fail, or was begun in an earlier run: it waits for the parts and for me only.
    Checking,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FixRequest {
    /// The tool whose call asked for it.
    pub(super) tool: String,
    /// What is missing, in a sentence without its full stop.
    pub(super) why: String,
}

/// What a turn keeps from one agent's process to the next.
#[derive(Default)]
pub(super) struct TaskLife {
    /// The agent's chat that has my message.
    pub(super) chat: Option<String>,
    /// The task was started again: nothing I wrote allows a step, and only what I forbade counts.
    pub(super) again: bool,
    /// Its chat is being loaded, to go on in it.
    pub(super) carries_on: bool,
    /// The last step it asked for before it paused, by its place. 0: none.
    pub(super) earlier: i64,
    /// Whether a question about a step of before the pause waits for my answer. `None`: to be read from the
    /// stores, as a step, its outcome or an answer changed since.
    pub(super) asked: Option<bool>,
    /// What waited for an answer when it paused, and so did not run.
    pub(super) not_started: Vec<String>,
    /// What each change it made with EVY's own tools before that was answered, by its digest, in order.
    /// The first that is asked for again gets the first answer.
    pub(super) own_answers: Vec<(String, serde_json::Value)>,
}

impl TaskLife {
    /// The task starts again from my message, in a new chat of the agent.
    pub(super) fn begins_again(&mut self) {
        self.again = true;
        self.chat = None;
        self.not_started.clear();
    }
}

#[derive(Clone)]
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
