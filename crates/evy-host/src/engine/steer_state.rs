//! The messages I sent while a turn ran, as that turn knows them: being read, on their way to the
//! agent, or taken by it.

use evy_contracts::record::SteeringMessage;

use super::turn_state::AbortOnDrop;
use crate::api::WaitingPrompt;

/// What may still steer one turn, and what did.
#[derive(Default)]
pub(super) struct Steering {
    /// In the order I sent them.
    candidates: Vec<Candidate>,
    in_flight: Option<InFlight>,
    /// Those the turn's runtime cannot take, by id. Only a withdrawal takes one out of the line
    /// while the turn runs.
    unsteerable: Vec<String>,
    /// What the agent took, in order.
    pub taken: Vec<SteeringMessage>,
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

    /// The turn's runtime cannot be steered, so `message_id` is not read and only waits in line.
    pub(super) fn cannot_take(&mut self, message_id: String) {
        self.unsteerable.push(message_id);
    }

    pub(super) fn unsteerable(&self) -> &[String] {
        &self.unsteerable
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
        if self.in_flight.is_some() {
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
        self.unsteerable.retain(|id| *id != prompt.message_id);
        if let Some(sent) = &mut self.in_flight
            && sent.message_id == prompt.message_id
        {
            sent.withdrawn = Some(prompt);
        }
    }

    /// Nothing is in flight any more. Returns the id of what was, and the message itself if I took
    /// it back meanwhile.
    pub(super) fn landed(&mut self) -> Option<(String, Option<WaitingPrompt>)> {
        let sent = self.in_flight.take()?;
        Some((sent.message_id, sent.withdrawn))
    }
}
