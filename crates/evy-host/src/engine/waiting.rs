//! How the messages I send move through the line ([`WaitingLine`]): into it while a turn runs, out
//! of it when I take one back, and on to a turn of their own once nothing runs. What makes one join
//! the running turn instead is in [`super::steer`].
//!
//! [`WaitingLine`]: super::waiting_state::WaitingLine

use anyhow::Result;

use super::turn::Turn;
use super::turn_state::{HeldPrompt, Origin};
use super::{Core, Exit};
use crate::api::{ActiveTurn, Event, PromptRefusal, WaitingPrompt};
use crate::config::Component;

impl Turn {
    /// The turn as the app sees it. `None` while I was not told of it: its message still waits, or
    /// I took it back.
    pub(super) fn shown(&self) -> Option<ActiveTurn> {
        self.untold.is_none().then(|| ActiveTurn {
            conversation_id: self.conversation_id.clone(),
            message_id: self.message_id.clone(),
            runtime: self.runtime,
            user_text: self.user_text.clone(),
            started_at_ms: self.started_at_ms,
            cancelling: self.cancelling,
            scheduled: self.scheduled.is_some(),
        })
    }
}

impl Core {
    /// A message I sent: it starts a turn, or waits in line while one runs.
    pub(super) fn take_prompt(&mut self, prompt: WaitingPrompt) {
        if self.turn.is_none() || self.admission_error().is_some() {
            return self.admit_mine(prompt);
        }
        let refusal = match self.waiting.add(&prompt) {
            Ok(true) => return self.read_steer(prompt),
            Ok(false) => (PromptRefusal::LineFull, "the line is full".to_owned()),
            Err(e) => (PromptRefusal::NotSaved, format!("{e:#}")),
        };
        let message_id = prompt.message_id;
        let origin = Origin::Owner { message_id };
        self.refuse_prompt(prompt.conversation_id, prompt.text, &origin, refusal);
    }

    fn admit_mine(&mut self, prompt: WaitingPrompt) {
        let message_id = prompt.message_id;
        let origin = Origin::Owner { message_id };
        self.admit_prompt(prompt.conversation_id, prompt.text, origin);
    }

    pub(super) fn withdraw_waiting(&mut self, message_id: &str) {
        let withdrawn = self.waiting.withdraw(message_id);
        let Some(withdrawn) = self.line_saved(withdrawn) else {
            return;
        };
        let line = if let Some(prompt) = withdrawn {
            let line = format!("message withdrawn in {}", prompt.conversation_id);
            let held = (self.held.as_mut()).filter(|held| held.prompt.message_id == message_id);
            if let Some(held) = held {
                held.untold.withdrawn = true;
            } else if let Some(turn) = self.turn.as_mut() {
                let own = turn.message_id.as_deref() == Some(message_id);
                if let Some(untold) = turn.untold.as_mut().filter(|_| own) {
                    untold.withdrawn = true;
                    self.cancel_turn();
                } else {
                    turn.steering.withdraw(prompt);
                }
            }
            line
        } else {
            "message not withdrawn: it is not waiting".to_owned()
        };
        self.log.info(Component::Engine, line);
    }

    /// What a change of the line returned. One that could not be written stops the host: the next
    /// start would lose a message or run one twice.
    pub(super) fn line_saved<T>(&mut self, changed: Result<T>) -> Option<T> {
        match changed {
            Ok(value) => Some(value),
            Err(e) => {
                self.log.error(Component::Engine, format!("{e:#}"));
                self.stop = Some(Exit::Abort("the waiting messages could not be saved"));
                None
            }
        }
    }

    /// Starts the next message once nothing runs and EVY takes prompts: the one the agent holds,
    /// else the front of the line. Called after every input, so the line moves on after a turn, a
    /// switch or a restart alike, and never while one of them is half done. A message that cannot
    /// start is refused, and the next one gets its turn.
    pub(super) fn start_waiting(&mut self) {
        if self.turn.is_some() || self.stop.is_some() {
            return;
        }
        // A connection that ended took what its agent held with it, and the message still waits.
        if let Some(held) = self.held.take()
            && self.admission_error().is_none()
            && (self.conn()).is_some_and(|conn| conn.id() == held.conn_id)
        {
            self.start_held(held);
        }
        while self.turn.is_none()
            && self.stop.is_none()
            && let Some(prompt) = self.waiting.front().cloned()
            && self.admission_error().is_none()
        {
            let message_id = prompt.message_id.clone();
            self.admit_mine(prompt);
            self.leave_line(&message_id);
        }
    }

    /// Starts the turn of the message the agent kept, which stays in line until I am told of that
    /// turn ([`Self::tell_held`]). One I took back is stopped at once.
    fn start_held(&mut self, held: HeldPrompt) {
        let withdrawn = held.untold.withdrawn;
        let prompt = held.prompt.clone();
        self.admit_prompt(prompt.conversation_id, prompt.text, Origin::Held(held));
        if self.turn.is_none() {
            self.leave_line(&prompt.message_id);
        } else if withdrawn {
            self.cancel_turn();
        }
    }

    /// The agent showed that it runs the message of the active turn, or that turn ends: I am told
    /// that it started, if I was not yet. `false`: I am not told. I took the message back, or EVY
    /// is closing, and then it still waits at the next start.
    pub(super) fn tell_held(&mut self) -> bool {
        let closing = self.closing.is_some();
        let Some(turn) = self.turn.as_mut() else {
            return false;
        };
        let Some(untold) = &turn.untold else {
            return true;
        };
        if untold.withdrawn || closing {
            return false;
        }
        turn.untold = None;
        let started = turn.started_event();
        let message_id = turn.message_id.clone();
        self.emit(started);
        if let Some(message_id) = message_id {
            self.leave_line(&message_id);
        }
        true
    }

    /// Shows a piece of the active turn's reply, unless I was not told of that turn.
    pub(super) fn emit_reply(&self, event: Event) {
        if (self.turn.as_ref()).is_some_and(|turn| turn.untold.is_none()) {
            self.emit(event);
        }
    }

    /// The message `message_id` starts the active turn, or is done with when there is none.
    pub(super) fn leave_line(&mut self, message_id: &str) {
        let left = match &self.turn {
            Some(turn) => self.waiting.hand(message_id, &turn.turn_id),
            None => self.waiting.withdraw(message_id),
        };
        self.line_saved(left);
    }
}
