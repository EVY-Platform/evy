//! What the ids of my Google account stand for, as Google's own answers in this launch named them. A
//! step on any other id is refused, and no question ever shows what the model says an id is.
//!
//! Kept in memory for the launch and bounded; never logged.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;

use evy_contracts::PREFLIGHT;
use evy_contracts::runtime_names::ResultEnvelope;
use jiff::civil::Date;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::contract::{IdOf, Listing};

/// Somebody else of whom an answer of Google's had the address.
#[derive(Clone, Debug)]
pub(crate) struct Person {
    pub address: String,
    /// The names Google gave for it.
    pub names: BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) enum Item {
    Email {
        subject: String,
        /// Who wrote it, or began the conversation.
        sender: Person,
    },
    Event(Event),
}

#[derive(Clone)]
pub(crate) struct Event {
    pub title: String,
    pub(super) start: String,
    /// Everybody else who has it. Rooms are left out.
    pub guests: Vec<Person>,
    /// Who invited me, when that is somebody else.
    pub organizer: Option<Person>,
    pub series: Series,
}

#[derive(Clone)]
pub(crate) enum Series {
    Single,
    /// One of the event that repeats and has this id.
    Part(String),
    /// Every one of them.
    Whole,
}

impl Event {
    /// The day it begins, as its calendar shows it.
    pub(crate) fn day(&self) -> Option<Date> {
        const DATE: usize = "2027-01-05".len();
        self.start.get(..DATE)?.parse().ok()
    }

    fn is_part_of(&self, whole: &str) -> bool {
        matches!(&self.series, Series::Part(of) if of == whole)
    }

    fn add_guests(&mut self, guests: &[Person]) {
        for guest in guests {
            let same = |known: &Person| known.address.eq_ignore_ascii_case(&guest.address);
            if !self.guests.iter().any(same) {
                self.guests.push(guest.clone());
            }
        }
    }
}

/// What an id stands for. An id of an event is one of its calendar.
#[derive(PartialEq, Eq)]
struct Key {
    of: IdOf,
    calendar: Option<String>,
    id: String,
}

/// The owner's account, as the agent of one launch has it.
pub(crate) struct Account {
    /// Its address.
    pub(super) holder: String,
    /// The most ids kept, and the most people. The oldest makes room.
    max: usize,
    items: VecDeque<(Key, Item)>,
    people: VecDeque<Person>,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("items", &self.items.len())
            .field("people", &self.people.len())
            .finish_non_exhaustive()
    }
}

impl Account {
    pub(crate) fn new(holder: String, max: usize) -> Account {
        Account {
            holder,
            max,
            items: VecDeque::new(),
            people: VecDeque::new(),
        }
    }

    pub(super) fn is_holder(&self, address: &str) -> bool {
        self.holder.eq_ignore_ascii_case(address.trim())
    }

    /// What `id` stands for, in `calendar` unless that is the main one.
    pub(super) fn item(&self, of: IdOf, calendar: Option<&str>, id: &str) -> Option<&Item> {
        let found = |key: &Key| key.of == of && key.calendar.as_deref() == calendar && key.id == id;
        (self.items.iter()).find_map(|(key, item)| found(key).then_some(item))
    }

    /// Every other thing of the kind that Google named, besides `id`.
    pub(crate) fn others(&self, of: IdOf, id: &str) -> impl Iterator<Item = &Item> {
        (self.items.iter())
            .filter(move |(key, _)| key.of == of && key.id != id)
            .map(|(_, item)| item)
    }

    pub(crate) fn people(&self) -> impl Iterator<Item = &Person> + Clone {
        self.people.iter()
    }

    /// The one at `address`, with the names Google gave.
    pub(crate) fn person(&self, address: &str) -> Person {
        let address = address.trim();
        let known = |person: &&Person| person.address.eq_ignore_ascii_case(address);
        (self.people.iter()).find(known).cloned().unwrap_or(Person {
            address: address.to_owned(),
            names: BTreeSet::new(),
        })
    }

    /// `addresses` are guests of the event `id`, of every one of it when it repeats, and of the whole
    /// when it is one of those.
    pub(super) fn invite(&mut self, calendar: Option<&str>, id: &str, addresses: &[&str]) {
        let part_of = match self.item(IdOf::Event, calendar, id) {
            Some(Item::Event(Event {
                series: Series::Part(whole),
                ..
            })) => Some(whole.clone()),
            _ => None,
        };
        let guests: Vec<Person> = (addresses.iter())
            .filter(|address| !self.is_holder(address))
            .map(|address| self.person(address))
            .collect();
        for (key, item) in &mut self.items {
            let Item::Event(event) = item else { continue };
            let same = key.id == id || part_of.as_deref() == Some(&key.id) || event.is_part_of(id);
            if key.calendar.as_deref() == calendar && same {
                event.add_guests(&guests);
            }
        }
    }

    /// `id` stands for nothing any more, and neither does any part of an event that repeats.
    pub(super) fn forget(&mut self, of: IdOf, calendar: Option<&str>, id: &str) {
        self.items.retain(|(key, item)| {
            let part = matches!(item, Item::Event(event) if event.is_part_of(id));
            key.of != of || key.calendar.as_deref() != calendar || (key.id != id && !part)
        });
    }

    /// Learns what the answer `result` lists. `calendar` is the one that was asked about, unless that
    /// is the main one. The answer to a change is not believed when it has nobody of `guests`, who must
    /// be guests now.
    pub(super) fn learn(
        &mut self,
        lists: Listing,
        calendar: Option<&str>,
        result: &str,
        envelope: Option<&ResultEnvelope>,
        guests: &[String],
    ) {
        match lists {
            Listing::Threads => {
                for thread in answer::<Threads>(result, envelope).threads {
                    self.learn_thread(&thread);
                }
            }
            Listing::Thread => self.learn_thread(&answer(result, envelope)),
            Listing::Events => {
                for event in answer::<Events>(result, envelope).events {
                    self.learn_event(calendar, event);
                }
            }
            Listing::Event => {
                let event: GoogleEvent = answer(result, envelope);
                if guests.is_empty() || event.attendees.iter().any(|one| self.is_guest(one)) {
                    self.learn_event(calendar, event);
                }
            }
        }
    }

    fn learn_thread(&mut self, thread: &Thread) {
        for message in &thread.messages {
            let named = message.names.iter();
            for name in named {
                self.learn_person(&name.address, Some(&name.name));
            }
            let others = (message.to.iter()).chain(&message.cc).chain(&message.bcc);
            for address in others.chain([&message.sender]) {
                self.learn_person(address, None);
            }
        }
        for message in &thread.messages {
            self.learn_email(IdOf::Message, &message.id, message);
        }
        if let Some(first) = thread.messages.first() {
            self.learn_email(IdOf::Thread, &thread.id, first);
        }
    }

    /// A short form of an answer has no sender, and one has no subject. The first says nothing of the
    /// email, and the second does not take a known subject away.
    fn learn_email(&mut self, of: IdOf, id: &str, message: &Message) {
        if message.sender.trim().is_empty() {
            return;
        }
        let known = match self.item(of, None, id) {
            Some(Item::Email { subject, .. }) => Some(subject.clone()),
            _ => None,
        };
        let subject = (message.subject.clone()).or(known).unwrap_or_default();
        let sender = self.person(&message.sender);
        self.keep(of, None, id, Item::Email { subject, sender });
    }

    fn learn_event(&mut self, calendar: Option<&str>, event: GoogleEvent) {
        let guests = (event.attendees.iter()).chain(&event.organizer);
        for one in guests.filter(|one| !one.resource) {
            self.learn_person(&one.email, one.name.as_deref());
        }
        let other = |one: &Principal| self.is_guest(one).then(|| self.person(&one.email));
        let start = event.start.date_time.or(event.start.date);
        let mut item = Event {
            title: event.summary.unwrap_or_default(),
            start: start.unwrap_or_default(),
            guests: event.attendees.iter().filter_map(other).collect(),
            organizer: event.organizer.as_ref().and_then(other),
            series: Series::Single,
        };
        if let Some(series) = event.recurring_event_id {
            let mut whole = item.clone();
            whole.series = Series::Whole;
            // Another one of it may have more guests.
            if let Some(Item::Event(known)) = self.item(IdOf::Event, calendar, &series) {
                whole.add_guests(&known.guests);
            }
            self.keep(IdOf::Event, calendar, &series, Item::Event(whole));
            item.series = Series::Part(series);
        } else if !event.recurrence.is_empty() {
            item.series = Series::Whole;
        }
        self.keep(IdOf::Event, calendar, &event.id, Item::Event(item));
    }

    /// Whether it is somebody else, and no room.
    fn is_guest(&self, one: &Principal) -> bool {
        let known = !one.resource && !one.is_me && !one.email.trim().is_empty();
        known && !self.is_holder(&one.email)
    }

    fn keep(&mut self, of: IdOf, calendar: Option<&str>, id: &str, item: Item) {
        if id.is_empty() {
            return;
        }
        let key = Key {
            of,
            calendar: calendar.map(str::to_owned),
            id: id.to_owned(),
        };
        self.items.retain(|(known, _)| *known != key);
        if self.items.len() >= self.max {
            self.items.pop_front();
        }
        self.items.push_back((key, item));
    }

    fn learn_person(&mut self, address: &str, name: Option<&str>) {
        let address = address.trim();
        if address.is_empty() || self.is_holder(address) {
            return;
        }
        let known = (self.people.iter())
            .position(|person| person.address.eq_ignore_ascii_case(address))
            .and_then(|at| self.people.remove(at));
        let mut person = known.unwrap_or_else(|| self.person(address));
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        person.names.extend(name.map(str::to_owned));
        if self.people.len() >= self.max {
            self.people.pop_front();
        }
        self.people.push_back(person);
    }
}

/// The server's answer in what a hook reports: its structured content, or the same as text, which is
/// all Hermes keeps of an answer that has both. An answer of any other shape lists nothing.
fn answer<T: DeserializeOwned + Default>(result: &str, envelope: Option<&ResultEnvelope>) -> T {
    let read = || -> Option<T> {
        let mut reported: Map<String, Value> = serde_json::from_str(result).ok()?;
        let structured = reported.remove(&PREFLIGHT.report.structured_content);
        let answer = match structured.filter(|answer| !answer.is_null()) {
            Some(structured) => structured,
            None => match reported.remove(&envelope?.result)? {
                Value::String(text) => serde_json::from_str(&text).ok()?,
                value => value,
            },
        };
        serde_json::from_value(answer).ok()
    };
    read().unwrap_or_default()
}

/// What EVY reads of the answers, by Google's own names for the fields.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Threads {
    threads: Vec<Thread>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Thread {
    id: String,
    messages: Vec<Message>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Message {
    id: String,
    subject: Option<String>,
    sender: String,
    #[serde(rename = "toRecipients")]
    to: Vec<String>,
    #[serde(rename = "ccRecipients")]
    cc: Vec<String>,
    #[serde(rename = "bccRecipients")]
    bcc: Vec<String>,
    #[serde(rename = "addressDisplayNames")]
    names: Vec<DisplayName>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DisplayName {
    #[serde(rename = "displayName")]
    name: String,
    #[serde(rename = "emailAddress")]
    address: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Events {
    events: Vec<GoogleEvent>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GoogleEvent {
    id: String,
    summary: Option<String>,
    start: Start,
    attendees: Vec<Principal>,
    organizer: Option<Principal>,
    recurring_event_id: Option<String>,
    recurrence: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Start {
    date: Option<String>,
    date_time: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Principal {
    email: String,
    #[serde(rename = "displayName")]
    name: Option<String>,
    #[serde(rename = "self")]
    is_me: bool,
    /// A room.
    resource: bool,
}

#[cfg(test)]
mod tests;
