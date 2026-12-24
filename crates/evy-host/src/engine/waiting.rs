//! How the messages I send move through the line ([`WaitingLine`]): into it while a turn runs, out
//! of it when I take one back, and on to a turn of their own once nothing runs. What makes one join
//! the running turn instead is in [`super::steer`].
//!
//! [`WaitingLine`]: super::waiting_state::WaitingLine

use anyhow::Result;

use super::turn_state::{HeldPrompt, Origin};
use super::{Core, Exit};
use crate::api::{PromptRefusal, WaitingPrompt};
use crate::config::Component;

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
                held.withdrawn = true;
            } else if let Some(turn) = self.turn.as_mut() {
                turn.steering.withdraw(prompt);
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

    /// Starts the turn of the message the agent already runs. One I took back is stopped at once.
    fn start_held(&mut self, held: HeldPrompt) {
        let withdrawn = held.withdrawn;
        let prompt = held.prompt.clone();
        self.admit_prompt(prompt.conversation_id, prompt.text, Origin::Held(held));
        self.leave_line(&prompt.message_id);
        if withdrawn {
            self.cancel_turn();
        }
    }

    /// The message `message_id` starts the active turn, or was refused when there is none.
    fn leave_line(&mut self, message_id: &str) {
        let left = match &self.turn {
            Some(turn) => self.waiting.hand(message_id, &turn.turn_id),
            None => self.waiting.withdraw(message_id),
        };
        self.line_saved(left);
    }
}
