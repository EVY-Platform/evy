//! What EVY has listed from the accounts, by id. A tool that acts on an id takes only one listed
//! before, so the question can say which email or event it is, and who else is in it.

use std::collections::{HashMap, VecDeque};

use super::call::PRIMARY;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    /// The Google account's address, or what a saved permission calls the Notes app's account.
    pub holder: String,
    /// The calendar an event is in.
    pub calendar: Option<String>,
    pub id: String,
}

impl Key {
    /// An email or a note of `holder`.
    pub(crate) fn of(holder: &str, id: &str) -> Key {
        Key {
            holder: holder.to_owned(),
            calendar: None,
            id: id.to_owned(),
        }
    }

    /// An event of the account `email`, whose main calendar has two names.
    pub(crate) fn event(email: &str, calendar: Option<&String>, id: &str) -> Key {
        let other = calendar.filter(|calendar| !calendar.eq_ignore_ascii_case(email));
        Key {
            calendar: Some(other.map_or(PRIMARY, String::as_str).to_owned()),
            ..Key::of(email, id)
        }
    }

    pub(crate) fn is_in_main(&self) -> bool {
        self.calendar.as_deref() == Some(PRIMARY)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Email {
        subject: String,
        from: String,
    },
    Note {
        title: String,
    },
    Calendar {
        name: String,
    },
    Event {
        title: String,
        /// When it starts, as Google writes it.
        start: Option<String>,
        /// Everyone invited but the owner of the account.
        guests: Vec<String>,
        /// Who the answer to an invitation goes to, when that is someone else.
        organizer: Option<String>,
        /// Its version when it was listed.
        etag: String,
    },
}

/// The latest `max` items.
#[derive(Default)]
pub(super) struct Listed {
    items: HashMap<Key, Item>,
    order: VecDeque<Key>,
}

impl Listed {
    pub(super) fn add(&mut self, key: Key, item: Item, max: usize) {
        if self.items.insert(key.clone(), item).is_some() {
            self.order.retain(|known| *known != key);
        }
        self.order.push_back(key);
        while self.order.len() > max {
            if let Some(oldest) = self.order.pop_front() {
                self.items.remove(&oldest);
            }
        }
    }

    pub(super) fn get(&self, key: &Key) -> Option<&Item> {
        self.items.get(key)
    }

    /// Nothing of `holder` is known any more.
    pub(super) fn forget(&mut self, holder: &str) {
        self.items.retain(|key, _| key.holder != holder);
        self.order.retain(|key| key.holder != holder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_listed_again_outlives_what_was_not() {
        let mut listed = Listed::default();
        let key = |id: &str| Key::of("me@example.com", id);
        for id in ["a", "b", "a", "c"] {
            let title = id.to_owned();
            listed.add(key(id), Item::Note { title }, 2);
        }
        assert!(listed.get(&key("b")).is_none());
        assert!(listed.get(&key("a")).is_some() && listed.get(&key("c")).is_some());
    }
}
