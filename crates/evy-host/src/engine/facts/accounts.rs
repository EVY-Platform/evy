//! The facts of a step in the owner's Google account: what it touches there, whom it reaches besides
//! the owner, and what a question shows of it. One mechanism reads the arguments of every tool, by
//! the meaning `config/contracts/tool-facts.json` gives each; what an id stands for comes from
//! [`Account`], never from the model.

use std::collections::BTreeMap;

use evy_contracts::Denial;
use evy_contracts::runtime_names::ResultEnvelope;
use serde_json::Value;

use super::contract::{AccountTool, Argument, IdOf, Line, Listing, TOOL_FACTS};
use super::listed::{Account, Item, Person, Series};
use crate::engine::policy::table::{Audience, EffectKind};
use crate::engine::policy::{Destination, Facts, Place};

/// A step in the account, as a question shows it and as my request is compared with it.
#[derive(Clone)]
pub(crate) struct Step {
    pub rule: &'static AccountTool,
    pub lines: Vec<(Line, String)>,
    /// Everybody else it reaches.
    pub people: Vec<Person>,
    pub acts_on: Option<ActedOn>,
    /// My answer to an invitation, with the words of mine that ask for it.
    pub answer: Option<&'static [String]>,
}

/// What a step acts on, as Google named it.
#[derive(Clone)]
pub(crate) struct ActedOn {
    pub of: IdOf,
    pub id: String,
    pub item: Item,
}

impl Step {
    /// Whether it is about every one of an event that repeats.
    pub(crate) fn whole_series(&self) -> bool {
        let item = self.acts_on.as_ref().map(|on| &on.item);
        matches!(item, Some(Item::Event(event)) if matches!(event.series, Series::Whole))
    }
}

/// Whether an argument with this value says something.
fn is_set(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(true) | Value::Number(_) => true,
    }
}

/// `value` as I am shown it: `None` for one that no line can hold.
fn shown(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::Array(items) => {
            let items: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
            Some(items?.join(", "))
        }
        Value::Null | Value::Object(_) => None,
    }
}

/// One address and nothing else: `None` for a value that may hold a second one.
fn address(value: &Value) -> Option<&str> {
    let text = value.as_str()?.trim();
    let (local, domain) = text.split_once('@')?;
    let plain = |c: char| !c.is_whitespace() && !c.is_control() && !"@,;:<>()[]\"\\".contains(c);
    let fits = |part: &str| !part.is_empty() && part.chars().all(plain);
    (fits(local) && fits(domain)).then_some(text)
}

/// The addresses in `value`: a list of them, or of guests of whom nothing is said that I would not see.
fn addresses<'a>(value: &'a Value) -> Option<Vec<&'a str>> {
    let guest = |value: &'a Value| match value {
        Value::Object(fields) => {
            let known = &TOOL_FACTS.accounts.attendee;
            let all_known = (fields.iter()).all(|(name, v)| known.contains(name) || !is_set(v));
            all_known.then(|| address(fields.get("email")?)).flatten()
        }
        value => address(value),
    };
    match value {
        Value::Null => Some(Vec::new()),
        Value::Array(items) => items.iter().map(guest).collect(),
        value => Some(vec![address(value)?]),
    }
}

/// `id` unless it is the owner's own calendar.
fn other_calendar<'a>(account: &Account, id: Option<&'a str>) -> Option<&'a str> {
    let main = &TOOL_FACTS.accounts.main_calendar;
    id.filter(|id| !id.is_empty() && id != main && !account.is_holder(id))
}

/// The calendar a call with `arguments` is on, unless it is the main one.
fn calendar<'a>(rule: &AccountTool, account: &Account, arguments: &'a Value) -> Option<&'a str> {
    let named = (rule.arguments.iter())
        .find(|(_, argument)| matches!(argument, Argument::Calendar))
        .and_then(|(name, _)| arguments.get(name)?.as_str());
    other_calendar(account, named)
}

/// The facts and the step of a call, or why EVY refuses it. `private` is what they are for a step that
/// stays with the owner.
pub(super) fn step(
    rule: &'static AccountTool,
    arguments: &Value,
    account: &Account,
    private: Facts,
) -> Result<(Facts, Step), Denial> {
    Reading::of(rule, account, arguments)?.derived(private)
}

/// What the arguments of a call say, as far as they are read.
struct Reading<'a> {
    rule: &'static AccountTool,
    account: &'a Account,
    calendar: Option<&'a str>,
    lines: BTreeMap<Line, Vec<String>>,
    people: Vec<Person>,
    acts_on: Option<ActedOn>,
    answer: Option<&'static [String]>,
}

impl<'a> Reading<'a> {
    fn of(
        rule: &'static AccountTool,
        account: &'a Account,
        arguments: &'a Value,
    ) -> Result<Reading<'a>, Denial> {
        let given = arguments.as_object().ok_or(Denial::Unbound)?;
        let mut reading = Reading {
            rule,
            account,
            calendar: calendar(rule, account, arguments),
            lines: BTreeMap::new(),
            people: Vec::new(),
            acts_on: None,
            answer: None,
        };
        for (name, value) in given.iter().filter(|(_, value)| !value.is_null()) {
            // Google may get an argument EVY has no word on.
            let argument = rule.arguments.get(name).ok_or(Denial::Unbound)?;
            reading.argument(argument, value)?;
        }
        // Google would refuse it, and no question could say whom it goes to.
        let addressed = |argument: &Argument| match argument {
            Argument::Reaches(line) => reading.lines.contains_key(line),
            _ => false,
        };
        if rule.effect == EffectKind::Send && !rule.arguments.values().any(addressed) {
            return Err(Denial::Unbound);
        }
        if let Some(calendar) = reading.calendar {
            reading.line(Line::Calendar, calendar.to_owned());
            // Others may see what is in any calendar but the main one, and nothing says who.
            if rule.effect != EffectKind::Read {
                reading.reach(account.person(calendar));
            }
        }
        Ok(reading)
    }

    fn line(&mut self, line: Line, text: String) {
        self.lines.entry(line).or_default().push(text);
    }

    fn reach(&mut self, person: Person) {
        let same = |known: &Person| known.address.eq_ignore_ascii_case(&person.address);
        if !self.account.is_holder(&person.address) && !self.people.iter().any(same) {
            self.people.push(person);
        }
    }

    fn argument(&mut self, argument: &'static Argument, value: &Value) -> Result<(), Denial> {
        match argument {
            Argument::Unbound if is_set(value) => return Err(Denial::Unbound),
            Argument::Routine | Argument::Unbound => {}
            Argument::Calendar => drop(value.as_str().ok_or(Denial::Unbound)?),
            Argument::Shows(line) => self.line(*line, shown(value).ok_or(Denial::Unbound)?),
            Argument::Reaches(_) if !is_set(value) => {}
            Argument::Reaches(line) => {
                for address in addresses(value).ok_or(Denial::Unbound)? {
                    self.line(*line, address.to_owned());
                    self.reach(self.account.person(address));
                }
            }
            Argument::ActsOn(of) => self.act_on(*of, value.as_str().ok_or(Denial::NotListed)?)?,
            Argument::Answers(of) => {
                if is_set(value) {
                    let id = value.as_str().ok_or(Denial::NotListed)?;
                    let item = self.account.item(*of, None, id).ok_or(Denial::NotListed)?;
                    self.line(Line::Answers, item.words());
                }
            }
            Argument::Labels(line) => {
                let labels = shown(value).ok_or(Denial::Unbound)?;
                let refused = &TOOL_FACTS.accounts.refused_labels;
                let deletes = (labels.split(", "))
                    .any(|label| refused.iter().any(|r| r.eq_ignore_ascii_case(label.trim())));
                if deletes {
                    return Err(Denial::Unbound);
                }
                self.line(*line, labels);
            }
            Argument::OneOf(values) => {
                let fits = value
                    .as_str()
                    .is_some_and(|v| values.iter().any(|w| w == v));
                if is_set(value) && !fits {
                    return Err(Denial::Unbound);
                }
            }
            Argument::Answer(answers) => {
                let given = value.as_str().ok_or(Denial::Unbound)?;
                self.answer = Some(answers.get(given).ok_or(Denial::Unbound)?);
                self.line(Line::Answer, given.to_owned());
            }
        }
        Ok(())
    }

    fn act_on(&mut self, of: IdOf, id: &str) -> Result<(), Denial> {
        let calendar = self.calendar.filter(|_| of == IdOf::Event);
        let item = (self.account.item(of, calendar, id)).ok_or(Denial::NotListed)?;
        self.acts_on = Some(ActedOn {
            of,
            id: id.to_owned(),
            item: item.clone(),
        });
        let words = item.words();
        let Item::Event(event) = item else {
            self.line(Line::Email, words);
            return Ok(());
        };
        self.line(Line::Event, words);
        if let Some(word) = event.series.word() {
            self.line(Line::Series, word.to_owned());
        }
        if let Some(organizer) = &event.organizer {
            self.line(Line::Organizer, organizer.address.clone());
        }
        for guest in &event.guests {
            self.line(Line::Guests, guest.address.clone());
        }
        if self.rule.effect != EffectKind::Read {
            // An answer goes to who invited me. The guests of an event have it in their own calendars, so
            // they see any other change whether or not Google emails them.
            let answers = self.rule.effect == EffectKind::Submit && event.organizer.is_some();
            let guests = event.guests.iter().filter(|_| !answers);
            for person in guests.chain(&event.organizer) {
                self.reach(person.clone());
            }
        }
        Ok(())
    }

    fn derived(self, mut facts: Facts) -> Result<(Facts, Step), Denial> {
        facts.account = Some(self.account.holder.clone());
        if !self.people.is_empty() {
            let who: Vec<&str> = self.people.iter().map(|p| p.address.as_str()).collect();
            facts.destination = Destination::new(Place::External, Some(who.join(", ")))
                .ok()
                .ok_or(Denial::Unbound)?;
            facts.audience = Audience::New;
        }
        facts.resource.document = self.acts_on.as_ref().map(|on| on.id.clone());
        let joined = |(line, values): (Line, Vec<String>)| (line, values.join(", "));
        let step = Step {
            rule: self.rule,
            lines: self.lines.into_iter().map(joined).collect(),
            people: self.people,
            acts_on: self.acts_on,
            answer: self.answer,
        };
        Ok((facts, step))
    }
}

/// The addresses that a call names for `line`.
fn named<'a>(rule: &AccountTool, line: Line, arguments: &'a Value) -> Vec<&'a str> {
    let of = |argument: &Argument| matches!(argument, Argument::Reaches(of) if *of == line);
    (rule.arguments.iter().filter(|(_, argument)| of(argument)))
        .filter_map(|(name, _)| addresses(arguments.get(name)?))
        .flatten()
        .collect()
}

/// The id a call acts on, and what of.
fn acts_on<'a>(rule: &AccountTool, arguments: &'a Value) -> Option<(IdOf, &'a str)> {
    rule.arguments
        .iter()
        .find_map(|(name, argument)| match argument {
            Argument::ActsOn(of) => Some((*of, arguments.get(name)?.as_str()?)),
            _ => None,
        })
}

/// A call with `arguments` may run from now on, and nothing may ever say how it went. Whom it invites
/// counts as a guest at once.
pub(crate) fn allowed(rule: &AccountTool, account: &mut Account, arguments: &Value) {
    if let Some((IdOf::Event, id)) = acts_on(rule, arguments) {
        let calendar = calendar(rule, account, arguments).map(str::to_owned);
        let invited = named(rule, Line::Invited, arguments);
        account.invite(calendar.as_deref(), id, &invited);
    }
}

/// Whether an event has a guest once a call with `arguments` changed it, as far as EVY knows.
fn leaves_guests(
    rule: &AccountTool,
    account: &Account,
    calendar: Option<&str>,
    arguments: &Value,
) -> bool {
    let known = acts_on(rule, arguments).and_then(|(of, id)| account.item(of, calendar, id));
    let known = match known {
        Some(Item::Event(event)) => event.guests.as_slice(),
        _ => &[],
    };
    let uninvited = named(rule, Line::Uninvited, arguments);
    let stays = |guest: &str| {
        !uninvited
            .iter()
            .any(|gone| gone.eq_ignore_ascii_case(guest))
    };
    known.iter().any(|guest| stays(&guest.address))
        || (named(rule, Line::Guests, arguments).into_iter()).any(stays)
}

/// A call with `arguments` ran. What EVY knew of a thing it changed is old, and `result`, its whole
/// answer as the hook wrapped it, may have the new state. One without any guest does not say it when the
/// event must have some.
pub(crate) fn completed(
    rule: &AccountTool,
    account: &mut Account,
    arguments: &Value,
    result: Option<&str>,
    envelope: Option<&ResultEnvelope>,
) {
    let calendar = calendar(rule, account, arguments).map(str::to_owned);
    let calendar = calendar.as_deref();
    let learns = rule.lists.zip(result);
    let has_guests = matches!(learns, Some((Listing::Event, _)))
        && leaves_guests(rule, account, calendar, arguments);
    if let Some((of, id)) = acts_on(rule, arguments)
        && matches!(rule.effect, EffectKind::Edit | EffectKind::Delete)
    {
        account.forget(of, calendar, id);
    }
    if let Some((lists, result)) = learns {
        account.learn(lists, calendar, result, envelope, has_guests);
    }
}

impl Series {
    /// How [`Line::Series`] calls it.
    fn word(&self) -> Option<&'static str> {
        match self {
            Series::Single => None,
            Series::Part(_) => Some("part"),
            Series::Whole => Some("whole"),
        }
    }
}

impl Item {
    /// In one line, as Google named it.
    fn words(&self) -> String {
        match self {
            Item::Email { subject, sender } => {
                (format!("{subject} ({})", sender.address).trim_start()).to_owned()
            }
            Item::Event(event) => format!("{} ({})", event.title, event.start),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
