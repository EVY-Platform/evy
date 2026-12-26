//! What EVY says in a conversation: each message is a row of the chat store, updated in place while
//! what it tells of goes on.

use evy_contracts::messages::EvyMessage;

use super::Core;
use super::messages_state::Saying;
use crate::api::{Event, StoreName};

impl Core {
    /// Says it, in the open message of its kind and subject when there is one.
    pub(super) fn say(&mut self, saying: Saying) {
        let same = |m: &&EvyMessage| m.kind == saying.kind && m.subject == saying.subject;
        let message = if let Some(open) = self.snap.messages.iter().find(same) {
            let message = saying.over(open);
            if message == *open {
                return;
            }
            message
        } else {
            saying.new_message(self.clock.now_ms(), self.waiting.front())
        };
        self.keep_message(message);
    }

    /// Saves `message` and shows it.
    fn keep_message(&mut self, message: EvyMessage) {
        if let Err(error) = self.store.save_message(&message) {
            return self.store_failed(StoreName::Chat, &error);
        }
        let open = &mut self.snap.messages;
        open.retain(|m| m.id != message.id);
        if message.open {
            open.push(message.clone());
            open.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
        }
        self.emit(Event::MessageChanged(message));
    }
}
