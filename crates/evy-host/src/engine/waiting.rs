//! How the messages I send move through the line ([`WaitingLine`]): into it while a turn runs, out
//! of it when I take one back, and on to a turn of their own once nothing runs. What makes one join
//! the running turn instead is in [`super::steer`].
//!
//! [`WaitingLine`]: super::waiting_state::WaitingLine

use anyhow::Result;

use super::Core;
use super::turn::Turn;
use super::turn_state::Origin;
use crate::api::{ActiveTurn, PromptRefusal, StoreName, WaitingPrompt};
use crate::config::Component;

impl Turn {
    /// The turn as the app sees it.
    pub(super) fn shown(&self) -> ActiveTurn {
        ActiveTurn {
            conversation_id: self.conversation_id.clone(),
            message_id: self.message_id.clone(),
            runtime: self.runtime,
            user_text: self.user_text.clone(),
            started_at_ms: self.started_at_ms,
            cancelling: self.cancelling,
            scheduled: self.scheduled.is_some(),
        }
    }
}

impl Core {
    /// A message I sent: it starts a turn, or waits in line while one runs.
    pub(super) fn take_prompt(&mut self, prompt: WaitingPrompt) {
        let max = self.config.settings.engine().limits.max_message_bytes;
        if prompt.text.len() > max {
            let why = format!("the message is over {max} bytes");
            return self.refuse_mine(prompt, (PromptRefusal::TooLong, why));
        }
        if self.turn.is_none() || self.admission_error().is_some() {
            return self.admit_mine(prompt);
        }
        let refusal = match self.waiting.add(&prompt) {
            Ok(true) => return self.read_steer(prompt),
            Ok(false) => (PromptRefusal::LineFull, "the line is full".to_owned()),
            Err(e) => {
                self.store_failed(StoreName::Chat, &e);
                (PromptRefusal::NotSaved, format!("{e:#}"))
            }
        };
        self.refuse_mine(prompt, refusal);
    }

    fn refuse_mine(&self, prompt: WaitingPrompt, refusal: (PromptRefusal, String)) {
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
            if let Some(turn) = self.turn.as_mut() {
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
                self.store_failed(StoreName::Chat, &e);
                None
            }
        }
    }

    /// Starts the front message once nothing runs and EVY takes prompts. Called after every input,
    /// so the line moves on after a turn, a switch or a restart alike, and never while one of them is
    /// half done. A message that cannot start is refused, and the next one gets its turn.
    pub(super) fn start_waiting(&mut self) {
        while self.turn.is_none()
            && self.stop.get().is_none()
            && let Some(prompt) = self.waiting.front().cloned()
            && self.admission_error().is_none()
        {
            let message_id = prompt.message_id.clone();
            self.admit_mine(prompt);
            self.leave_line(&message_id);
        }
    }

    /// The message `message_id` starts the active turn, or is done with when there is none.
    fn leave_line(&mut self, message_id: &str) {
        let left = match &self.turn {
            Some(turn) => self.waiting.hand(message_id, &turn.turn_id),
            None => self.waiting.withdraw(message_id),
        };
        self.line_saved(left);
        if let Some(turn) = self.turn.as_mut() {
            turn.from_line = true;
        }
    }
}
