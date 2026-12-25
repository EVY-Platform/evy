//! Whether EVY takes a message now, and what happens to one it does not take.

use super::turn_state::Origin;
use super::{AfterStop, Core, Runtime, TEXT};
use crate::api::{Event, PromptRefusal, SwitchStep};
use crate::config::Component;

impl Core {
    /// Why EVY takes no message now, for the app and in words for the log. A running turn is no
    /// reason: a message sent meanwhile waits for it.
    pub(super) fn admission_error(&self) -> Option<(PromptRefusal, String)> {
        if self.closing.is_some() {
            return Some((PromptRefusal::Closing, "EVY is closing.".to_owned()));
        }
        if let Some(s) = &self.switch
            && s.admission_closed()
        {
            return Some(if s.step == SwitchStep::RollBack {
                let why = format!("EVY is going back to {}. Try again in a moment.", s.from);
                (PromptRefusal::SwitchingBack { to: s.from }, why)
            } else {
                let why = format!("EVY is switching to {}. Try again in a moment.", s.to);
                (PromptRefusal::Switching { to: s.to }, why)
            });
        }
        if let Some(tool) = self.tools.holding() {
            let why = format!("EVY is updating {tool}. Try again in a moment.");
            return Some((PromptRefusal::Updating, why));
        }
        let failed = |why: &str| {
            let why = format!("EVY can't answer right now: {why}");
            Some((PromptRefusal::RuntimeFailed, why))
        };
        match &self.runtime {
            Runtime::Running(_) => None,
            Runtime::Failed { error } => failed(error),
            Runtime::Stopping {
                then: AfterStop::Fail { why },
                ..
            } => failed(&self.stopped_text(why, &TEXT.runtime_stops.stopping)),
            _ => Some((
                PromptRefusal::NotReady,
                "EVY is getting ready. Try again in a moment.".to_owned(),
            )),
        }
    }

    /// EVY does not take the prompt. A message of mine goes back to the app whole.
    pub(super) fn refuse_prompt(
        &self,
        conversation_id: String,
        text: String,
        origin: &Origin,
        (reason, why): (PromptRefusal, String),
    ) {
        self.log
            .info(Component::Engine, format!("prompt refused: {why}"));
        self.emit(match origin.message_id() {
            Some(message_id) => Event::PromptRefused {
                message_id: message_id.to_owned(),
                conversation_id,
                text,
                reason,
            },
            None => Event::TurnFailed {
                conversation_id,
                error: why,
                cancelled: false,
            },
        });
    }
}
