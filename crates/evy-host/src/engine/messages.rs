//! What EVY says in a conversation: each message is a row of the chat store, updated in place while
//! what it tells of goes on. An answer goes to what acts for the message's kind.

use evy_contracts::messages::{EvyMessage, MessageKind};

use super::Core;
use super::messages_state::Saying;
use super::standing_state::STANDING_IN;
use crate::api::{Event, StoreName};
use crate::config::Component;

impl Core {
    /// Says it, in the open message of its kind and subject when there is one.
    pub(super) fn say(&mut self, saying: Saying) {
        let message = if let Some(open) = self.open_message(saying.kind, &saying.subject) {
            let message = saying.over(open);
            if message == *open {
                return;
            }
            message
        } else {
            saying.new_message(self.clock.now_ms(), self.waiting.first())
        };
        self.keep_message(message);
    }

    pub(super) fn open_message(&self, kind: MessageKind, subject: &str) -> Option<&EvyMessage> {
        let mut open = self.snap.messages.iter();
        open.find(|m| m.kind == kind && m.subject == subject)
    }

    /// Nothing can be answered to `message` any more.
    pub(super) fn close_message(&mut self, message: EvyMessage) {
        self.keep_message(EvyMessage {
            progress: None,
            open: false,
            ..message
        });
    }

    /// My answer `choice` to the message `id`, as it was at `revision`. It does nothing when the
    /// message is closed, says something else by now or has no such answer.
    pub(super) fn answer_message(&mut self, id: &str, revision: u64, choice: &str) {
        let asked = (self.snap.messages.iter())
            .find(|m| m.id == id && m.revision == revision && m.takes(choice));
        let Some(message) = asked.cloned() else {
            let line = format!("an answer to message {id} came too late: {choice}");
            return self.log.info(Component::Engine, line);
        };
        match message.kind {
            MessageKind::MissedRun => self.answer_missed(message, choice),
            MessageKind::UnsureAction => self.answer_unsure(message, choice),
            MessageKind::Fix => self.answer_fix(&message.subject, choice),
            MessageKind::Notice if message.subject == STANDING_IN => self.try_mine(),
            MessageKind::Notice => {
                let line = "nothing acts on an answer to a notice";
                self.log.error(Component::Engine, line);
            }
        }
    }

    /// Saves `message` and shows it.
    pub(super) fn keep_message(&mut self, message: EvyMessage) {
        if let Err(error) = self.store.save_message(&message) {
            return self.store_failed(StoreName::Chat, &error);
        }
        self.show_message(message);
    }

    /// Shows `message`, which is saved.
    pub(super) fn show_message(&mut self, message: EvyMessage) {
        let open = &mut self.snap.messages;
        open.retain(|m| m.id != message.id);
        if message.open {
            open.push(message.clone());
            open.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
        }
        self.emit(Event::MessageChanged(message));
    }
}
