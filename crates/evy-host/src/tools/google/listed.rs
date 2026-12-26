//! What EVY has listed from the accounts, by id. A tool that acts on an id takes only one listed
//! before, so the question can say which email or event it is, and who else is in it.

use std::collections::VecDeque;

use super::call::PRIMARY;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    /// The Google account's address, or what a saved permission calls the Notes app's account.
    holder: String,
    /// The calendar an event is in.
    calendar: Option<String>,
    id: String,
}

/// Whether `calendar` is the main one of the account `email`, which has two names.
pub(crate) fn is_main(email: &str, calendar: &str) -> bool {
    calendar == PRIMARY || calendar.eq_ignore_ascii_case(email)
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

    /// An event of the account `email`.
    pub(crate) fn event(email: &str, calendar: Option<&String>, id: &str) -> Key {
        let other = calendar.filter(|calendar| !is_main(email, calendar));
        Key {
            calendar: Some(other.map_or(PRIMARY, String::as_str).to_owned()),
            ..Key::of(email, id)
        }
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

/// The latest items, the last listed at the end.
#[derive(Default)]
pub(super) struct Listed(VecDeque<(Key, Item)>);

impl Listed {
    /// Adds `item`, and keeps at most `max`.
    pub(super) fn add(&mut self, key: Key, item: Item, max: usize) {
        self.0.retain(|(known, _)| *known != key);
        self.0.push_back((key, item));
        if self.0.len() > max {
            self.0.pop_front();
        }
    }

    pub(super) fn get(&self, key: &Key) -> Option<&Item> {
        (self.0.iter())
            .find(|(known, _)| known == key)
            .map(|(_, item)| item)
    }

    /// Nothing of `holder` is known any more.
    pub(super) fn forget(&mut self, holder: &str) {
        self.0.retain(|(key, _)| key.holder != holder);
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
