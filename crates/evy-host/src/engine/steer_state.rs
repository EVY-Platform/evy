//! The messages I sent while a turn ran, as that turn knows them: being read, on their way to the
//! agent, taken by it, or kept by it for later.

use evy_contracts::record::SteeringMessage;

use super::turn_state::AbortOnDrop;
use crate::acp::{PromptStream, TurnOutcome};
use crate::api::WaitingPrompt;

/// What may still steer one turn, and what did.
#[derive(Default)]
pub(super) struct Steering {
    /// In the order I sent them.
    candidates: Vec<Candidate>,
    in_flight: Option<InFlight>,
    /// What the agent took, in order.
    pub taken: Vec<SteeringMessage>,
    /// The agent ended the turn while a message was in flight. Whether the turn had that message
    /// has to be known before the turn is saved.
    ended: Option<TurnOutcome>,
}

struct Candidate {
    message_id: String,
    /// `None` once it was read, and is about the task in hand.
    reading: Option<AbortOnDrop>,
}

/// The message the agent was given and has not answered for.
struct InFlight {
    message_id: String,
    /// The message, once I took it back.
    withdrawn: Option<WaitingPrompt>,
}

impl Steering {
    pub(super) fn read(&mut self, message_id: String, reading: AbortOnDrop) {
        self.candidates.push(Candidate {
            message_id,
            reading: Some(reading),
        });
    }

    /// The reading of `message_id` ended. Unless the message `steers`, it only waits in line.
    pub(super) fn answered(&mut self, message_id: &str, steers: bool) {
        if !steers {
            return self.forget(message_id);
        }
        let candidate = (self.candidates.iter_mut()).find(|c| c.message_id == message_id);
        if let Some(candidate) = candidate {
            candidate.reading = None;
        }
    }

    fn forget(&mut self, message_id: &str) {
        self.candidates.retain(|c| c.message_id != message_id);
    }

    /// The next message to give the agent, which is in flight from now on. One at a time, and none
    /// overtakes a message sent before it that is still being read.
    pub(super) fn send_next(&mut self) -> Option<String> {
        if self.in_flight.is_some() || self.ended.is_some() {
            return None;
        }
        let read = (self.candidates.first()).is_some_and(|first| first.reading.is_none());
        let message_id = read.then(|| self.candidates.remove(0).message_id)?;
        self.in_flight = Some(InFlight {
            message_id: message_id.clone(),
            withdrawn: None,
        });
        Some(message_id)
    }

    /// I took `prompt` back. One in flight is kept: the agent may have it, and its answer decides.
    pub(super) fn withdraw(&mut self, prompt: WaitingPrompt) {
        self.forget(&prompt.message_id);
        if let Some(sent) = &mut self.in_flight
            && sent.message_id == prompt.message_id
        {
            sent.withdrawn = Some(prompt);
        }
    }

    /// The agent answered for the message in flight. Returns the message if I took it back
    /// meanwhile.
    pub(super) fn landed(&mut self) -> Option<WaitingPrompt> {
        self.in_flight.take()?.withdrawn
    }

    /// The agent ended the turn: `outcome`, or `None` when it is kept for
    /// [`take_end`](Self::take_end).
    pub(super) fn end(&mut self, outcome: TurnOutcome) -> Option<TurnOutcome> {
        if self.in_flight.is_none() {
            return Some(outcome);
        }
        self.ended = Some(outcome);
        None
    }

    pub(super) fn has_ended(&self) -> bool {
        self.ended.is_some()
    }

    /// The end that was kept, once nothing is in flight.
    pub(super) fn take_end(&mut self) -> Option<TurnOutcome> {
        self.ended.take_if(|_| self.in_flight.is_none())
    }
}

/// A message the agent kept instead of taking it into the running turn. It runs it by itself once
/// that turn ends, so it must not be sent again.
pub(super) struct HeldPrompt {
    pub message_id: String,
    pub session_id: String,
    pub conn_id: u64,
    /// The message, once I took it back: the agent is told to stop as soon as it starts it.
    pub withdrawn: Option<WaitingPrompt>,
    /// The turn it was sent to steer.
    pub sent_to: String,
    pub stream: PromptStream,
}

/// The turn of a [`HeldPrompt`] before the agent showed any of it. If nothing comes, the turn it
/// was sent to had the message after all.
pub(super) struct Unannounced {
    pub message_id: String,
    pub sent_to: String,
    pub withdrawn: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(message_id: &str) -> Candidate {
        Candidate {
            message_id: message_id.to_owned(),
            reading: None,
        }
    }

    /// The agent can end the turn before its answer about a message reaches the loop.
    #[test]
    fn the_end_of_a_turn_waits_for_the_message_in_flight() {
        let mut steering = Steering::default();
        assert_eq!(
            steering.end(TurnOutcome::EndTurn),
            Some(TurnOutcome::EndTurn)
        );
        steering.candidates = vec![read("first"), read("second")];
        assert_eq!(steering.send_next().as_deref(), Some("first"));
        assert_eq!(steering.send_next(), None, "one at a time");

        assert_eq!(steering.end(TurnOutcome::EndTurn), None);
        assert_eq!(steering.take_end(), None);
        assert_eq!(steering.landed(), None);
        assert_eq!(steering.send_next(), None, "the turn is over");
        assert_eq!(steering.take_end(), Some(TurnOutcome::EndTurn));
    }
}
