//! How far EVY has read what I asked for in a turn, and the answer of one reading. And whether the
//! model was asked what a site is about.

use crate::engine::intent::{Candidates, Failure};
use crate::engine::turn_state::AbortOnDrop;

/// What the owner asked for in the turn, as far as EVY has read it.
#[derive(Default)]
pub(super) enum Intent {
    /// A scheduled turn: nobody wrote its message just now, so there is nothing to read.
    #[default]
    None,
    /// The message of an interactive turn, which no reading is about. The next native step starts
    /// one, when the model is done with the agent's reply.
    Deferred(String),
    /// The message is being read, for the `attempt`th time; steps wait. Dropping it cancels the call.
    Pending {
        text: String,
        attempt: u32,
        /// Which of the turn's readings this is.
        number: u32,
        _extraction: AbortOnDrop,
    },
    Ready {
        text: String,
        candidates: Candidates,
    },
}

impl Intent {
    /// Whether steps can be decided on it.
    pub(super) fn settled(&self) -> bool {
        matches!(self, Intent::None | Intent::Ready { .. })
    }

    /// Ends a reading in progress: its answer, even one already queued, decides nothing.
    pub(super) fn cancel(&mut self) {
        if let Intent::Pending { text, .. } = self {
            *self = Intent::Deferred(std::mem::take(text));
        }
    }

    /// Ends the reading `number`, which answered: its message, and for which time it was read. `None`
    /// when that is not the reading in progress.
    pub(super) fn answered(&mut self, number: u32) -> Option<(String, u32)> {
        let (text, attempt) = match self {
            Intent::Pending {
                text,
                attempt,
                number: current,
                ..
            } if *current == number => (text.clone(), *attempt),
            _ => return None,
        };
        self.cancel();
        Some((text, attempt))
    }
}

/// The model is asked what a site is about for the `attempt`th time, or was and failed.
pub(super) struct Naming {
    pub(super) attempt: u32,
    /// Which question this is: no other of this process has the number.
    pub(super) number: u64,
    /// Why it failed; asked once more when nothing else keeps the model busy.
    pub(super) failed: Option<Failure>,
}

/// What the local model answered in the turn `generation`'s reading `number`.
pub(crate) struct Reading {
    pub(super) generation: u64,
    pub(super) conn_id: Option<u64>,
    pub(super) number: u32,
    pub(super) result: Result<Candidates, Failure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_answer_queued_from_an_earlier_reading_is_dropped() {
        let running = tokio::spawn(std::future::pending::<()>());
        let mut intent = Intent::Pending {
            text: "said".to_owned(),
            attempt: 1,
            number: 2,
            _extraction: AbortOnDrop(running.abort_handle()),
        };
        assert_eq!(intent.answered(1), None);
        assert!(matches!(intent, Intent::Pending { .. }));
        assert_eq!(intent.answered(2), Some(("said".to_owned(), 1)));
        assert!(running.await.unwrap_err().is_cancelled());
        assert_eq!(intent.answered(2), None);
    }
}
