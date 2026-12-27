//! Messages about the task in hand: they join the running turn instead of waiting for it to end.
//!
//! [`Core::read_steer`] has the local model read a message that joined the line
//! ([`super::intent::steer`]). [`Core::steer_next`] gives the running agent the ones that are about
//! its task, one at a time, and [`Core::on_steered`] does what the agent's answer says. Whatever
//! does not steer runs as a turn of its own ([`super::waiting`]). While the task is paused, its messages wait
//! to be read until it carries on ([`Core::read_put_off`]).
//!
//! Only a message that arrives from me during the turn is ever read. One that a restart put back in
//! line ([`super::waiting_state::WaitingLine::open`]) is not, and so never steers.

use evy_contracts::answers::Layer;
use evy_contracts::parts::Blocked;
use evy_contracts::runtime_names::Feature;

use super::health_state::Asker;
use super::intent::Failure;
use super::intent::steer::{SteerAbout, SteerQuestion, SteerReading};
use super::turn_state::AbortOnDrop;
use super::{Core, TaskMsg};
use crate::acp::Steered;
use crate::api::{Event, WaitingPrompt};
use crate::config::Component;

impl Core {
    /// A message joined the line. During a pause it is read once the task carries on. What else blocks the
    /// work can be the model that would read it, or a switch that only lets the task finish.
    pub(super) fn may_steer(&mut self, prompt: WaitingPrompt) {
        let blocked = self.blocked();
        let leaving = matches!(
            blocked,
            Some(Blocked::Closing | Blocked::Switching { .. } | Blocked::SwitchingBack { .. })
        );
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.paused() && !leaving) {
            turn.steering.put_off(prompt.message_id);
        } else if blocked.is_none() {
            self.read_steer(prompt);
        }
    }

    /// The paused task carries on: the messages that were put off are read, for its new generation.
    pub(super) fn read_put_off(&mut self) {
        let put_off = self.turn.as_mut().map(|turn| turn.steering.take_put_off());
        for message_id in put_off.unwrap_or_default() {
            if let Some(prompt) = self.waiting.get(&message_id).cloned() {
                self.read_steer(prompt);
            }
        }
    }

    /// Reads a message that waits for the running turn, off the loop. Not when it cannot steer that
    /// turn: the task is in another chat, carries no instruction of mine or is being stopped, or its
    /// runtime cannot be steered. The reading is cancelled when the turn is retired.
    pub(super) fn read_steer(&mut self, prompt: WaitingPrompt) {
        let Some(turn) = &self.turn else {
            return;
        };
        let mine = turn.conversation_id == prompt.conversation_id && turn.scheduled.is_none();
        if !mine || turn.cancelling || !self.snap.has(turn.runtime, Feature::Steering) {
            return;
        }
        let question = SteerQuestion {
            task: turn.user_text.clone(),
            message: prompt.text,
        };
        let generation = turn.generation;
        let conn_id = self.conn().map(|conn| conn.id());
        let timeout = self.config.settings.engine().steer.timeout;
        let reader = self.steer_reader.clone();
        let message_id = prompt.message_id.clone();
        let answer = move |result| TaskMsg::SteerRead {
            generation,
            conn_id,
            message_id,
            result,
        };
        let failed = answer.clone();
        let task = self.spawn_task(
            async move {
                let reading = tokio::time::timeout(timeout, reader.read(question)).await;
                answer(reading.unwrap_or_else(|_| Err(Failure::Timeout).into()))
            },
            move |_| failed(Err(Failure::Unreachable).into()),
        );
        if let Some(turn) = self.turn.as_mut() {
            turn.steering.read(prompt.message_id, AbortOnDrop(task));
        }
    }

    /// An answer for a turn that ended changes nothing: the message is in line and runs next.
    pub(super) fn on_steer_read(
        &mut self,
        generation: u64,
        conn_id: Option<u64>,
        message_id: &str,
        reading: SteerReading,
    ) {
        let Some(turn) = self.turn_of(generation, conn_id) else {
            return;
        };
        let steers = reading.about == SteerAbout::Now && !turn.cancelling;
        turn.steering.answered(message_id, steers);
        if let Some(reason) = reading.failure {
            let line = format!("could not tell what a waiting message is about ({reason})");
            self.log.info(Component::Engine, line);
            if reason.is_of_the_model() {
                self.request_full_check(self.part_of(Layer::Steering), Asker::Health);
            }
        }
    }

    /// Gives the running agent the next message about its task. Called after every input, so a
    /// message waits for the prompt to be sent, for the one before it, and for me to answer every
    /// permission question: it is never itself such an answer. One that would make all I asked for
    /// longer than EVY can check stays in line, for a turn of its own.
    pub(super) fn steer_next(&mut self) {
        let Some(conn) = self.conn().cloned() else {
            return;
        };
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancelling || turn.approvals.asking() {
            return;
        }
        let Some(session_id) = turn.streaming_session().map(str::to_owned) else {
            return;
        };
        let max = self.config.settings.engine().limits.max_message_bytes;
        while let Some(message_id) = turn.steering.send_next() {
            let prompt = self.waiting.get(&message_id);
            let fits = prompt.filter(|prompt| turn.said_with(&prompt.text).len() <= max);
            if fits.is_some_and(|prompt| conn.steer(&session_id, &prompt.text)) {
                return;
            }
            turn.steering.landed();
        }
    }

    /// The agent answered for the message in flight.
    pub(super) fn on_steered(&mut self, steered: Steered) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some((message_id, withdrawn)) = turn.steering.landed() else {
            return;
        };
        match steered {
            // One I took back too late is part of the turn all the same.
            Steered::Taken => {
                let handed = self.waiting.hand(&message_id, &turn.turn_id);
                let handed = self.line_saved(handed).flatten();
                if let Some(prompt) = handed {
                    self.join_turn(prompt);
                }
            }
            Steered::Refused if withdrawn => self.drop_withdrawn(&message_id),
            Steered::Refused => {}
        }
    }

    /// The message `message_id`, which I took back on its way to the agent, is in no turn.
    pub(super) fn drop_withdrawn(&mut self, message_id: &str) {
        let dropped = self.waiting.withdraw(message_id);
        self.line_saved(dropped);
    }

    /// The running turn has the message: it leaves the line, and what I ask for is read again.
    fn join_turn(&mut self, prompt: WaitingPrompt) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let message = turn.steering_message(prompt.text);
        turn.steering.taken.push(message.clone());
        let turn_id = turn.turn_id.clone();
        let asked = (!turn.cancelling).then(|| turn.said());
        let line = format!("turn {turn_id} took a message sent while it ran");
        self.log.info(Component::Engine, line);
        self.emit(Event::PromptSteered {
            message_id: prompt.message_id,
            turn_id,
            message,
        });
        if let Some(asked) = asked {
            self.reread_intent(asked);
        }
    }
}
