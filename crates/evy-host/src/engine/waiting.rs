//! How the messages I send move through the line ([`WaitingLine`]), the only way in: each is saved
//! there first, leaves it when I take it back, and starts a task of its own once nothing runs and
//! nothing blocks. What makes one join the running turn instead is in [`super::steer`].
//!
//! [`WaitingLine`]: super::waiting_state::WaitingLine

use anyhow::Result;

use super::Core;
use super::turn::Turn;
use super::turn_state::TurnPhase;
use crate::api::{ActiveTurn, PromptRefusal, StoreName, TurnStage, WaitingPrompt};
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
            stage: match self.phase {
                TurnPhase::Streaming { .. } => TurnStage::Sent,
                TurnPhase::Paused { .. } => TurnStage::Paused,
                TurnPhase::Session { .. } | TurnPhase::Attaching { .. } => TurnStage::Preparing,
            },
            cancelling: self.cancelling,
            scheduled: self.scheduled.is_some(),
        }
    }
}

impl Core {
    /// A message I sent. Once it is saved EVY has it: it starts a task in this same step of the loop
    /// ([`Self::start_waiting`]), steers the one that runs, or waits.
    pub(super) fn take_prompt(&mut self, prompt: WaitingPrompt) {
        let max = self.config.settings.engine().limits.max_message_bytes;
        if prompt.text.len() > max {
            let why = format!("the message is over {max} bytes");
            return self.refuse_prompt(prompt, PromptRefusal::TooLong { limit: max }, &why);
        }
        match self.waiting.add(&prompt) {
            // What blocks the work can be the model that would read it.
            Ok(true) if self.blocked().is_none() => self.read_steer(prompt),
            Ok(true) => {}
            Ok(false) => {
                let limit = self.config.settings.engine().limits.max_waiting;
                let refusal = PromptRefusal::LineFull { limit };
                self.refuse_prompt(prompt, refusal, "the line is full");
            }
            Err(e) => {
                self.store_failed(StoreName::Chat, &e);
                self.refuse_prompt(prompt, PromptRefusal::NotSaved, &format!("{e:#}"));
            }
        }
    }

    pub(super) fn withdraw_waiting(&mut self, message_id: &str) {
        let turn = self.turn.as_mut();
        if turn.is_some_and(|turn| turn.steering.withdraw(message_id)) {
            self.waiting.leave(message_id);
            let line = "message withdrawn on its way to the agent, which may still take it";
            return self.log.info(Component::Engine, line);
        }
        let withdrawn = self.waiting.withdraw(message_id);
        let Some(withdrawn) = self.line_saved(withdrawn) else {
            return;
        };
        let line = match withdrawn {
            Some(prompt) => format!("message withdrawn in {}", prompt.conversation_id),
            None => "message not withdrawn: it is not waiting".to_owned(),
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

    /// Starts the front task once nothing runs and nothing blocks. Called after every input, so the
    /// line moves on after a turn, a switch or a restart alike, and never while one of them is half
    /// done. Its chat is read before its rows have the turn's id, so that one whose chat cannot be read
    /// goes on waiting, and is opened after: a crash in between starts the same task again.
    pub(super) fn start_waiting(&mut self) {
        let idle = self.turn.is_none() && self.stop.get().is_none();
        if !idle || self.waiting.is_empty() || self.blocked().is_some() {
            return;
        }
        let Some(task) = self.waiting.front() else {
            return;
        };
        let Some(chat) = self.read_chat(&task.message.conversation_id) else {
            return;
        };
        let handed = self.waiting.begin(&task);
        if self.line_saved(handed).is_some() {
            self.admit_prompt(task, chat);
        }
    }
}
