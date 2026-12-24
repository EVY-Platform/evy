//! Messages about the task in hand: they join the running turn instead of waiting for it to end.
//!
//! [`Core::read_steer`] has the local model read a message that joined the line
//! ([`super::intent::steer`]). [`Core::steer_next`] gives the running agent the ones that are about
//! its task, one at a time, and [`Core::on_steered`] does what the agent's answer says. Whatever
//! does not steer runs as a turn of its own ([`super::waiting`]).
//!
//! Only a message that arrives from me during the turn is ever read. One that a restart put back in
//! line ([`super::waiting_state::WaitingLine::open`]) is not, and so never steers.

use evy_contracts::record::said;

use super::intent::Failure;
use super::intent::steer::{SteerAbout, SteerQuestion, SteerReading};
use super::turn_state::{AbortOnDrop, HeldPrompt, SentTo, Untold};
use super::{Core, TaskMsg};
use crate::acp::Steered;
use crate::api::{Event, WaitingPrompt};
use crate::config::Component;

impl Core {
    /// Reads a message that waits for the running turn, off the loop. Not when it cannot be about
    /// the task in hand: that task is in another chat, carries no instruction of mine, or is being
    /// stopped. The reading is cancelled when the turn is retired.
    pub(super) fn read_steer(&mut self, prompt: WaitingPrompt) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let mine = turn.conversation_id == prompt.conversation_id && turn.scheduled.is_none();
        if !mine || turn.cancelling {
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
        }
    }

    /// Gives the running agent the next message about its task. Called after every input, so a
    /// message waits for the prompt to be sent, for the agent to show that it runs a message it kept,
    /// for the one before it, and for me to answer every permission question: it is never itself
    /// such an answer.
    pub(super) fn steer_next(&mut self) {
        let Some(conn) = self.conn().cloned() else {
            return;
        };
        let adapter = self.adapter(self.kind);
        let held = self.held.is_some();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancelling || held || turn.untold.is_some() || turn.approvals.asking() {
            return;
        }
        let Some(session_id) = turn.streaming_session().map(str::to_owned) else {
            return;
        };
        let Some(message_id) = turn.steering.send_next() else {
            return;
        };
        let prompt = self.waiting.get(&message_id);
        if !prompt.is_some_and(|prompt| adapter.steer(&conn, &session_id, &prompt.text)) {
            turn.steering.landed();
        }
    }

    /// The agent answered for the message in flight.
    pub(super) fn on_steered(&mut self, steered: Steered) {
        let conn_id = self.conn().map(|conn| conn.id());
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
                if let Some(prompt) = withdrawn.or(handed) {
                    self.join_turn(prompt);
                }
            }
            Steered::Held(stream) => {
                let session_id = turn.streaming_session().map(str::to_owned);
                let was_withdrawn = withdrawn.is_some();
                let prompt = withdrawn.or_else(|| self.waiting.get(&message_id).cloned());
                if let (Some(session_id), Some(conn_id), Some(prompt)) =
                    (session_id, conn_id, prompt)
                {
                    self.held = Some(HeldPrompt {
                        session_id,
                        conn_id,
                        untold: Untold {
                            // The agent sends nothing more for this turn: its reply stands at its
                            // end.
                            sent_to: SentTo {
                                turn_id: turn.turn_id.clone(),
                                message: turn.steering_message(prompt.text.clone()),
                            },
                            withdrawn: was_withdrawn,
                        },
                        stream,
                        prompt,
                    });
                }
            }
            Steered::Refused => {}
        }
    }

    /// The running turn has the message: it leaves the line, and what I ask for is read again.
    fn join_turn(&mut self, prompt: WaitingPrompt) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let message = turn.steering_message(prompt.text);
        turn.steering.taken.push(message.clone());
        let turn_id = turn.turn_id.clone();
        let asked = (!turn.cancelling).then(|| said(&turn.user_text, &turn.steering.taken));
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

    /// The turn of a message the agent had held never ran, and I was not told of it: the turn before
    /// had taken the message at its end. If that one is saved, the message is saved with it.
    pub(super) fn on_taken_before(&mut self) {
        let turn = self.turn.as_ref();
        let Some((untold, message_id)) =
            turn.and_then(|turn| turn.untold.as_ref().zip(turn.message_id.clone()))
        else {
            return self.fail_turn("EVY lost track of this message.".to_owned());
        };
        let SentTo { turn_id, message } = untold.sent_to.clone();
        if let Err(e) = self.store.add_steering(&turn_id, &message) {
            let error = format!("saving a message with turn {turn_id}: {e:#}");
            self.log.error(Component::Engine, error);
            return self.fail_turn(format!("EVY couldn't save this message: {e:#}"));
        }
        self.retire_turn();
        self.leave_line(&message_id);
        let line = format!("turn {turn_id} had taken a message as it ended");
        self.log.info(Component::Engine, line);
        self.emit(Event::PromptSteered {
            message_id,
            turn_id,
            message,
        });
    }
}
