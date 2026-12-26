//! The arguments of an account tool, read once into what the tool would do. The permission check and
//! the call itself read them the same way, so what I approve is what runs.

use evy_contracts::accounts::AccountAction;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::settings::GOOGLE;

/// The calendar Google calls the account's own.
pub(crate) const PRIMARY: &str = "primary";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Accounts,
    Connect,
    EmailSearch(Search),
    EmailRead(Item),
    EmailDraft(Letter),
    EmailSend(Letter),
    EmailOrganize(Labels),
    EmailTrash(Emails),
    CalendarList(Whole),
    CalendarEvents(Events),
    CalendarCreate(NewEvent),
    CalendarUpdate(ChangedEvent),
    CalendarDelete(DeletedEvent),
    CalendarRespond(Response),
    NotesSearch(NotesSearch),
    NotesRead(Item),
    NotesAppAccounts,
    NotesAppFind(FindNote),
    NotesAppRead(OneNote),
    NotesCreate(NewNote),
    NotesAppend(MoreNote),
}

/// Whose data a call is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holder<'a> {
    /// The address of a Google account, as the model wrote it.
    Google(&'a str),
    /// An account of Apple's Notes app, by its name there.
    NotesApp(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Whole {
    pub account: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    pub account: String,
    pub query: String,
    pub page: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotesSearch {
    pub account: String,
    pub query: Option<String>,
    pub page: Option<String>,
}

/// One email or note.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    pub account: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Letter {
    pub account: String,
    pub to: Vec<String>,
    pub cc: Option<Vec<String>>,
    pub bcc: Option<Vec<String>>,
    pub subject: String,
    pub body: String,
    pub reply_to: Option<String>,
}

impl Letter {
    pub(crate) fn cc(&self) -> &[String] {
        self.cc.as_deref().unwrap_or_default()
    }

    pub(crate) fn bcc(&self) -> &[String] {
        self.bcc.as_deref().unwrap_or_default()
    }

    /// Everyone who gets it, blind copies included.
    pub(crate) fn recipients(&self) -> Vec<&str> {
        (self.to.iter().chain(self.cc()).chain(self.bcc()))
            .map(String::as_str)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Labels {
    pub account: String,
    pub ids: Vec<String>,
    pub add: Option<Vec<String>>,
    pub remove: Option<Vec<String>>,
}

impl Labels {
    pub(crate) fn add(&self) -> &[String] {
        self.add.as_deref().unwrap_or_default()
    }

    pub(crate) fn remove(&self) -> &[String] {
        self.remove.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Emails {
    pub account: String,
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Events {
    pub account: String,
    pub calendar: Option<String>,
    pub from: String,
    pub to: String,
    pub query: Option<String>,
    pub page: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewEvent {
    pub account: String,
    pub calendar: Option<String>,
    pub title: String,
    pub start: String,
    pub end: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub guests: Option<Vec<String>>,
}

impl NewEvent {
    pub(crate) fn guests(&self) -> &[String] {
        self.guests.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangedEvent {
    pub account: String,
    pub calendar: Option<String>,
    pub id: String,
    pub title: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub notify_guests: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeletedEvent {
    pub account: String,
    pub calendar: Option<String>,
    pub id: String,
    pub notify_guests: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Response {
    pub account: String,
    pub calendar: Option<String>,
    pub id: String,
    pub answer: Answer,
}

evy_contracts::wire_enum! {
    /// Google's own words for the answers to an invitation.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Answer {
        Accepted => "accepted",
        Declined => "declined",
        Tentative => "tentative",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FindNote {
    pub notes_account: String,
    pub query: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OneNote {
    pub notes_account: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewNote {
    pub notes_account: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoreNote {
    pub notes_account: String,
    pub id: String,
    pub text: String,
}

impl Call {
    /// `None`: the arguments do not fit the tool.
    pub(crate) fn parse(action: AccountAction, arguments: &Value) -> Option<Call> {
        let call = match action {
            AccountAction::Accounts => Call::Accounts,
            AccountAction::Connect => Call::Connect,
            AccountAction::EmailSearch => Call::EmailSearch(read(arguments)?),
            AccountAction::EmailRead => Call::EmailRead(read(arguments)?),
            AccountAction::EmailDraft => Call::EmailDraft(read(arguments)?),
            AccountAction::EmailSend => Call::EmailSend(read(arguments)?),
            AccountAction::EmailOrganize => Call::EmailOrganize(read(arguments)?),
            AccountAction::EmailTrash => Call::EmailTrash(read(arguments)?),
            AccountAction::CalendarList => Call::CalendarList(read(arguments)?),
            AccountAction::CalendarEvents => Call::CalendarEvents(read(arguments)?),
            AccountAction::CalendarCreate => Call::CalendarCreate(read(arguments)?),
            AccountAction::CalendarUpdate => Call::CalendarUpdate(read(arguments)?),
            AccountAction::CalendarDelete => Call::CalendarDelete(read(arguments)?),
            AccountAction::CalendarRespond => Call::CalendarRespond(read(arguments)?),
            AccountAction::NotesSearch => Call::NotesSearch(read(arguments)?),
            AccountAction::NotesRead => Call::NotesRead(read(arguments)?),
            AccountAction::NotesAppAccounts => Call::NotesAppAccounts,
            AccountAction::NotesAppFind => Call::NotesAppFind(read(arguments)?),
            AccountAction::NotesAppRead => Call::NotesAppRead(read(arguments)?),
            AccountAction::NotesCreate => Call::NotesCreate(read(arguments)?),
            AccountAction::NotesAppend => Call::NotesAppend(read(arguments)?),
        };
        call.fits().then_some(call)
    }

    /// `None` for a call that is about no account's data.
    pub(crate) fn holder(&self) -> Option<Holder<'_>> {
        let account = match self {
            Call::Accounts | Call::Connect | Call::NotesAppAccounts => return None,
            Call::NotesAppFind(call) => return Some(Holder::NotesApp(&call.notes_account)),
            Call::NotesAppRead(call) => return Some(Holder::NotesApp(&call.notes_account)),
            Call::NotesCreate(call) => return Some(Holder::NotesApp(&call.notes_account)),
            Call::NotesAppend(call) => return Some(Holder::NotesApp(&call.notes_account)),
            Call::EmailSearch(call) => &call.account,
            Call::EmailRead(call) | Call::NotesRead(call) => &call.account,
            Call::EmailDraft(call) | Call::EmailSend(call) => &call.account,
            Call::EmailOrganize(call) => &call.account,
            Call::EmailTrash(call) => &call.account,
            Call::CalendarList(call) => &call.account,
            Call::CalendarEvents(call) => &call.account,
            Call::CalendarCreate(call) => &call.account,
            Call::CalendarUpdate(call) => &call.account,
            Call::CalendarDelete(call) => &call.account,
            Call::CalendarRespond(call) => &call.account,
            Call::NotesSearch(call) => &call.account,
        };
        Some(Holder::Google(account))
    }

    fn fits(&self) -> bool {
        match self {
            Call::EmailDraft(letter) => bare(&letter.recipients()) && one_line(&letter.subject),
            Call::EmailSend(letter) => {
                let all = letter.recipients();
                !all.is_empty() && bare(&all) && one_line(&letter.subject)
            }
            Call::EmailOrganize(call) => {
                // Each of these is another tool's to change, or Google's.
                let kept = |label: &String| {
                    (GOOGLE.kept_labels.iter().chain([&GOOGLE.notes_label]))
                        .any(|kept| kept.eq_ignore_ascii_case(label.trim()))
                };
                let mut labels = call.add().iter().chain(call.remove()).peekable();
                some_ids(&call.ids) && labels.peek().is_some() && !labels.any(kept)
            }
            Call::EmailTrash(call) => some_ids(&call.ids),
            Call::CalendarEvents(call) => ([&call.from, &call.to].into_iter())
                .all(|time| matches!(When::parse(time), Some(When::At(_)))),
            Call::CalendarCreate(call) => {
                let guests: Vec<&str> = call.guests().iter().map(String::as_str).collect();
                bare(&guests) && span(&call.start, &call.end)
            }
            Call::CalendarUpdate(call) => match (&call.start, &call.end) {
                (Some(start), Some(end)) => span(start, end),
                (None, None) => {
                    call.title.is_some() || call.location.is_some() || call.description.is_some()
                }
                _ => false,
            },
            _ => true,
        }
    }
}

fn read<T: DeserializeOwned>(arguments: &Value) -> Option<T> {
    T::deserialize(arguments).ok()
}

/// Whether `all` are bare addresses, and not too many. A name beside one could tell the owner something
/// else than where it goes.
fn bare(all: &[&str]) -> bool {
    let bare = |address: &&str| {
        let plain = |c: char| c.is_ascii_graphic() && !"<>()[]\\,;:\"".contains(c);
        address.chars().all(plain)
            && (address.split_once('@')).is_some_and(|(name, host)| {
                !name.is_empty() && !host.contains('@') && host.trim_matches('.').contains('.')
            })
    };
    all.len() <= GOOGLE.limits.recipients && all.iter().all(bare)
}

/// A line break in a header would start another header.
fn one_line(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

fn some_ids(ids: &[String]) -> bool {
    (1..=GOOGLE.limits.ids).contains(&ids.len())
}

/// When an event starts or ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum When {
    Day(Date),
    At(Timestamp),
}

impl When {
    /// `None` for a time without an offset, which could be anywhere.
    pub(super) fn parse(text: &str) -> Option<When> {
        if let Ok(at) = text.parse::<Timestamp>() {
            return Some(When::At(at));
        }
        let day = text.parse::<Date>().ok()?;
        (day.to_string() == text).then_some(When::Day(day))
    }
}

/// Whether `end` comes after `start`, in the same form.
fn span(start: &str, end: &str) -> bool {
    match (When::parse(start), When::parse(end)) {
        (Some(When::Day(start)), Some(When::Day(end))) => start < end,
        (Some(When::At(start)), Some(When::At(end))) => start <= end,
        _ => false,
    }
}
