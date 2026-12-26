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
    /// Read once the paused turn carries on, in the order I sent them.
    put_off: Vec<String>,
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
        self.put_off.retain(|id| id != message_id);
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

    /// The message `message_id` waits for the paused turn to carry on.
    pub(super) fn put_off(&mut self, message_id: String) {
        self.put_off.push(message_id);
    }

    /// The agent is gone: what it was given and what was still to come wait for the next one. Returns the
    /// message I took back on its way to the agent, which waits for nothing.
    pub(super) fn cut(&mut self) -> Option<String> {
        let sent = self.landed();
        let candidates = self.candidates.drain(..).map(|c| c.message_id);
        let (withdrawn, unanswered) = match sent {
            Some((message_id, true)) => (Some(message_id), None),
            Some((message_id, false)) => (None, Some(message_id)),
            None => (None, None),
        };
        let first = unanswered.into_iter().chain(candidates);
        self.put_off.splice(..0, first);
        withdrawn
    }

    /// The turn carries on: the messages to read again, or for the first time.
    pub(super) fn take_put_off(&mut self) -> Vec<String> {
        std::mem::take(&mut self.put_off)
    }

    /// Nothing is in flight any more. Returns the id of what was, and whether I took it back
    /// meanwhile.
    pub(super) fn landed(&mut self) -> Option<(String, bool)> {
        let sent = self.in_flight.take()?;
        Some((sent.message_id, sent.withdrawn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "first" is on its way to the agent, and "second" is being read.
    fn sending() -> Steering {
        let mut steering = Steering::default();
        for id in ["first", "second"] {
            let reading = tokio::spawn(std::future::pending::<()>());
            steering.read(id.to_owned(), AbortOnDrop(reading.abort_handle()));
        }
        steering.answered("first", true);
        assert_eq!(steering.send_next().as_deref(), Some("first"));
        steering
    }

    /// The agent's answer never comes, so the message is given again unless I took it back.
    #[tokio::test]
    async fn a_message_on_its_way_at_a_pause_is_put_off_before_the_next_one() {
        let mut steering = sending();
        assert_eq!(steering.cut(), None);
        steering.put_off("third".to_owned());
        assert_eq!(steering.take_put_off(), ["first", "second", "third"]);
        assert_eq!(steering.send_next(), None);

        let mut steering = sending();
        assert!(steering.withdraw("first"));
        assert_eq!(steering.cut().as_deref(), Some("first"));
        assert_eq!(steering.take_put_off(), ["second"]);
    }
}
