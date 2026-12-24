//! Whether EVY takes a message now, and what happens to one it does not take.

use super::turn_state::Origin;
use super::{AfterStop, Core, Runtime, TEXT};
use crate::api::{Event, PromptRefusal};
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
            let why = format!("EVY is switching to {}. Try again in a moment.", s.to);
            return Some((PromptRefusal::Switching { to: s.to }, why));
        }
        let failed = |why: &str| {
            let why = format!("EVY can't answer right now: {why}");
            Some((PromptRefusal::RuntimeFailed, why))
        };
        match &self.runtime {
            // An exited agent ends its prompt before the loop hears that it exited.
            Runtime::Running(conn) if !conn.is_closed() => None,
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
        self.emit(match origin {
            Origin::Owner { message_id } => Event::PromptRefused {
                message_id: message_id.clone(),
                conversation_id,
                text,
                reason,
            },
            Origin::Schedule(_) => Event::TurnFailed {
                conversation_id,
                error: why,
                cancelled: false,
            },
        });
    }
}
