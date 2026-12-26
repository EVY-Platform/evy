//! Whether EVY takes a message now, and what happens to one it does not take.

use evy_contracts::parts::{Blocked, troubles};

use super::Core;
use super::switch_state::Held;
use super::turn_state::Origin;
use crate::api::{Event, PromptRefusal};
use crate::config::Component;

impl Core {
    pub(super) fn held_by(&self) -> Option<Held<'_>> {
        let switch = self.switch.as_ref().map(Held::Switch);
        switch.or_else(|| self.tools.holding().map(Held::Update))
    }

    /// Why EVY takes no message now, for the app and in words for the log. A running turn is no
    /// reason: a message sent meanwhile waits for it.
    pub(super) fn admission_error(&self) -> Option<(PromptRefusal, String)> {
        self.blocked().as_ref().map(refusal)
    }

    /// Puts what holds the work back in the snapshot, with how a message is refused for it.
    pub(super) fn show_blocked(&mut self) {
        let blocked = self.blocked();
        self.snap.refuses = blocked.as_ref().map(|blocked| refusal(blocked).0);
        self.snap.blocked = blocked;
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
                said: false,
                cancelled: false,
                returned: None,
            },
        });
    }
}

/// How a message is refused for `blocked`: for the app, and in words for the log.
fn refusal(blocked: &Blocked) -> (PromptRefusal, String) {
    let later = |what: String| format!("EVY is {what}. Try again in a moment.");
    match blocked {
        Blocked::Closing => (PromptRefusal::Closing, "EVY is closing.".to_owned()),
        &Blocked::SwitchingBack { to } => (
            PromptRefusal::SwitchingBack { to },
            later(format!("going back to {to}")),
        ),
        &Blocked::Switching { to } => (
            PromptRefusal::Switching { to },
            later(format!("switching to {to}")),
        ),
        Blocked::Updating { tool } => (PromptRefusal::Updating, later(format!("updating {tool}"))),
        Blocked::Failed { parts } => {
            let why = format!("EVY can't answer right now: {}.", troubles(parts));
            (PromptRefusal::RuntimeFailed, why)
        }
        Blocked::GettingReady { .. } => {
            (PromptRefusal::NotReady, later("getting ready".to_owned()))
        }
    }
}
