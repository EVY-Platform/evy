//! What is to be said in a conversation, and the message it makes.

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};

use crate::api::WaitingPrompt;
use crate::fresh::new_id;

/// What EVY has to say about a subject.
#[derive(Clone, Debug)]
pub(super) struct Saying {
    pub(super) kind: MessageKind,
    pub(super) subject: String,
    /// The conversation of the work it is about. `None`: it is about no conversation's work.
    pub(super) conversation: Option<String>,
    pub(super) text: String,
    pub(super) progress: Option<String>,
    pub(super) buttons: Vec<MessageButton>,
    /// The raw error, to copy.
    pub(super) details: Option<String>,
    pub(super) open: bool,
}

impl Saying {
    /// A text to read about `subject`, with nothing to choose.
    pub(super) fn notice(conversation: String, subject: String, text: String) -> Saying {
        Saying {
            conversation: Some(conversation),
            ..Saying::news(subject, text)
        }
    }

    /// [`Self::notice`] about no conversation's work.
    pub(super) fn news(subject: String, text: String) -> Saying {
        Saying {
            kind: MessageKind::Notice,
            subject,
            conversation: None,
            text,
            progress: None,
            buttons: Vec::new(),
            details: None,
            open: false,
        }
    }

    /// The message it makes of `earlier`, in the same place. Its revision goes up when an answer to
    /// `earlier` would act on something else.
    pub(super) fn over(self, earlier: &EvyMessage) -> EvyMessage {
        let same = earlier.text == self.text && earlier.buttons == self.buttons;
        EvyMessage {
            id: earlier.id.clone(),
            revision: earlier.revision + u64::from(!same),
            conversation_id: earlier.conversation_id.clone(),
            created_at_ms: earlier.created_at_ms,
            kind: earlier.kind,
            subject: earlier.subject.clone(),
            text: self.text,
            progress: self.progress,
            buttons: self.buttons,
            details: self.details,
            open: self.open,
        }
    }

    /// The message it makes at `now`, when there is none to update.
    pub(super) fn new_message(self, now: i64, waiting: Option<&WaitingPrompt>) -> EvyMessage {
        EvyMessage {
            id: new_id(),
            revision: 1,
            conversation_id: conversation_for(self.conversation, waiting),
            created_at_ms: now,
            kind: self.kind,
            subject: self.subject,
            text: self.text,
            progress: self.progress,
            buttons: self.buttons,
            details: self.details,
            open: self.open,
        }
    }
}

/// Where a message goes: the conversation of the work it is about, else that of my first `waiting`
/// message, else a new one.
fn conversation_for(of_the_work: Option<String>, waiting: Option<&WaitingPrompt>) -> String {
    of_the_work
        .or_else(|| waiting.map(|prompt| prompt.conversation_id.clone()))
        .unwrap_or_else(new_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking(text: &str) -> Saying {
        Saying {
            kind: MessageKind::Fix,
            buttons: vec![MessageButton::answer("stop", "Stop")],
            open: true,
            ..Saying::notice("chat".to_owned(), "part".to_owned(), text.to_owned())
        }
    }

    #[test]
    fn the_revision_goes_up_when_an_answer_would_act_on_something_else() {
        let first = asking("one").new_message(1, None);
        assert_eq!(first.revision, 1);
        let mut moved = asking("one");
        moved.progress = Some("half way".to_owned());
        let moved = moved.over(&first);
        assert_eq!((moved.revision, moved.id.as_str()), (1, first.id.as_str()));
        assert_eq!(moved.progress.as_deref(), Some("half way"));
        assert_eq!(asking("two").over(&moved).revision, 2);
        let mut other = asking("one");
        other.buttons = vec![MessageButton::answer("again", "Try again")];
        assert_eq!(other.over(&moved).revision, 2);
    }

    #[test]
    fn a_message_goes_where_its_work_is_then_where_i_wait() {
        let waiting = WaitingPrompt {
            message_id: "m".to_owned(),
            conversation_id: "waiting".to_owned(),
            text: "text".to_owned(),
        };
        let place =
            |work: Option<&str>, waiting| conversation_for(work.map(str::to_owned), waiting);
        assert_eq!(place(Some("work"), Some(&waiting)), "work");
        assert_eq!(place(None, Some(&waiting)), "waiting");
        assert_ne!(place(None, None), place(None, None), "a new one each time");
    }
}
