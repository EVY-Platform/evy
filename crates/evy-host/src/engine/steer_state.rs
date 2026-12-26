//! The messages I sent while a turn ran, as that turn knows them: being read, on their way to the
//! agent, or taken by it.

use evy_contracts::record::SteeringMessage;

use super::turn_state::AbortOnDrop;

/// What may still steer one turn, and what did.
#[derive(Default)]
pub(super) struct Steering {
    /// In the order I sent them.
    candidates: Vec<Candidate>,
    in_flight: Option<InFlight>,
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
    /// I took it back.
    withdrawn: bool,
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
        if self.in_flight.is_some() {
            return None;
        }
        let read = (self.candidates.first()).is_some_and(|first| first.reading.is_none());
        let message_id = read.then(|| self.candidates.remove(0).message_id)?;
        self.in_flight = Some(InFlight {
            message_id: message_id.clone(),
            withdrawn: false,
        });
        Some(message_id)
    }

    /// I took the message `message_id` back. `true`: it is in flight. The agent may have it, and its
    /// answer decides.
    pub(super) fn withdraw(&mut self, message_id: &str) -> bool {
        self.forget(message_id);
        let sent = (self.in_flight.as_mut()).filter(|sent| sent.message_id == message_id);
        sent.map(|sent| sent.withdrawn = true).is_some()
    }

    /// The agent is gone: nothing that waits steers the turn any more.
    pub(super) fn cut(&mut self) {
        self.candidates.clear();
    }

    /// Nothing is in flight any more. Returns the id of what was, and whether I took it back
    /// meanwhile.
    pub(super) fn landed(&mut self) -> Option<(String, bool)> {
        let sent = self.in_flight.take()?;
        Some((sent.message_id, sent.withdrawn))
    }
}
