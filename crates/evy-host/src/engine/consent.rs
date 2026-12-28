//! Whether my message of this turn asks for one step in my Google account. A step that reaches somebody
//! needs a request that asks for its effect and names everybody it reaches; one that deletes, a request
//! that names the thing. What Google's answers say, an email's text among them, only tells who and what
//! a name of mine can mean: the names themselves come from my own words.
//!
//! The local model says which words of mine are a request and which forbid something. Everything else is
//! decided here, and whatever stays unclear is asked.

use std::collections::BTreeSet;

use jiff::civil::Date;

use super::facts::accounts::{ActedOn, Step};
use super::facts::contract::{Line, TOOL_FACTS};
use super::facts::listed::{Account, Item, Person, Series};
use super::intent::contract::{INTENT, Term, spoken};
use super::intent::{Candidate, Candidates, Exclusion, OwnerText};
use super::policy::table::{EffectKind, Kind, PERMISSIONS};
use super::policy::{Coverage, Operation, TaskSource};

/// The nature of a step on an email, as opposed to one in the calendar.
const EMAIL: &str = "correspondence";

mod days;
mod people;
use days::{Day, On};
use people::{Name, Read, all_words, read, words};

/// What of `op`, which is `step` in `account`, the `candidates` read from my `message` cover. Those whose
/// index is in `spent` were used for another step. I wrote the message `today`.
pub(super) fn covers(
    candidates: &Candidates,
    message: &str,
    op: &Operation,
    step: &Step,
    account: &Account,
    spent: &BTreeSet<usize>,
    today: Option<Date>,
) -> Coverage {
    let mut coverage = Coverage::none(op);
    if op.source() != TaskSource::Interactive || candidates.validate(message).is_err() {
        return coverage;
    }
    for exclusion in &candidates.exclusions {
        match forbids(exclusion, step, account, &candidates.requests) {
            Forbids::This => {
                coverage.prohibited = true;
                return coverage;
            }
            // Nothing is covered.
            Forbids::Perhaps => coverage.mismatch = true,
            Forbids::Another => {}
        }
    }
    // A condition on a request is one EVY cannot check.
    coverage.mismatch |= candidates.constraints.iter().any(|c| c.term == Term::Other);
    if coverage.mismatch || !candidates.unresolved.is_empty() {
        return coverage;
    }
    let message = OwnerText::of(message);
    let asks = |(at, request): &(usize, &Candidate)| {
        !spent.contains(at)
            && !candidates.takes_back(&request.evidence)
            && request.kind == Kind::Action
            && means(&step.rule.asked_by, &request.operation)
            && asks_for(request, &message, step, account, today)
    };
    if let Some((at, _)) = candidates.requests.iter().enumerate().find(asks) {
        coverage.kinds.insert(Kind::Action);
        coverage.requests.push((Kind::Action, at));
    }
    coverage
}

fn means(verbs: &[String], verb: &str) -> bool {
    verbs
        .iter()
        .any(|known| known.eq_ignore_ascii_case(verb.trim()))
}

fn asks_for(
    request: &Candidate,
    message: &OwnerText,
    step: &Step,
    account: &Account,
    today: Option<Date>,
) -> bool {
    let deletes = step.rule.effect == EffectKind::Delete;
    // Nothing says that I mean every one of an event that repeats.
    if step.whole_series() && (deletes || !step.people.is_empty()) {
        return false;
    }
    let Some((at, said)) = message.said(request.evidence.trim()) else {
        return false;
    };
    if step.answer.is_some_and(|answer| !gives(&said, answer)) {
        return false;
    }
    if deletes && !names_the_item(request, &said, message, step, account, today) {
        return false;
    }
    let (nature, verb) = (&step.rule.nature, request.operation.trim().to_lowercase());
    let Read {
        mut names,
        words: about,
    } = read(&said, nature, &verb, false);
    // What I delete has a name of its own.
    if !deletes && !is_of(nature, &verb, &about) {
        return false;
    }
    // "Email her": the model says who that is, and I named them before.
    if !names.iter().any(|name| name.sure) {
        let before = words(&message.until(Some(at)));
        let target = read(&request.target, nature, &verb, false).names;
        names.extend(target.into_iter().filter(|name| name.is_in(&before)));
    }
    step.people.iter().all(|person| {
        let others = step.people.iter().chain(account.people());
        names.iter().any(|name| name.means(person, others.clone()))
    })
}

/// Whether a request to do `verb`, `about` something, is one for a step of this `nature`. One about an
/// email covers nothing in the calendar, and the other way around.
fn is_of(nature: &str, verb: &str, about: &BTreeSet<String>) -> bool {
    let accounts = &TOOL_FACTS.accounts;
    let may_be_an_email = (TOOL_FACTS.account_rules())
        .any(|(_, rule)| rule.effect == EffectKind::Send && means(&rule.asked_by, verb));
    let email = !about.is_disjoint(&accounts.kinds[EMAIL]);
    let invites = !email && !about.is_disjoint(&accounts.invitations);
    if nature == EMAIL {
        !invites
    } else {
        !email && (invites || !may_be_an_email)
    }
}

/// Whether what I `said` has one of the words that ask for this `answer`.
fn gives(said: &str, answer: &[String]) -> bool {
    let said = format!(" {} ", spoken(said));
    answer
        .iter()
        .any(|word| said.contains(&format!(" {word} ")))
}

/// Whether every word of `request` that tells one thing from another is one of the item, and of no other
/// item that Google named. The days in it are those of an event.
fn names_the_item(
    request: &Candidate,
    said: &str,
    message: &OwnerText,
    step: &Step,
    account: &Account,
    today: Option<Date>,
) -> bool {
    let Some(ActedOn { of, id, item }) = &step.acts_on else {
        return false;
    };
    let target = telling_words(words(&request.target), step);
    if !target.is_subset(&words(&message.until(None))) {
        return false;
    }
    let (target, said) = (days::read(&request.target, today), days::read(said, today));
    let telling = telling_words(target.words.into_iter().chain(said.words).collect(), step);
    let days: Vec<Day> = target.days.into_iter().chain(said.days).collect();
    // One of an event that repeats has a day, and the event itself has none.
    let dated = !days.is_empty() && matches!(series(item), Some(Series::Part(_)));
    let another = |item: &Item| {
        let whole = matches!(series(item), Some(Series::Whole));
        !(dated && whole) && fits(item, &telling, &days, &[On::Surely, On::Perhaps])
    };
    !telling.is_empty()
        && fits(item, &telling, &days, &[On::Surely])
        && !account.others(*of, id).any(another)
}

/// Whether `item` has all of the `telling` words, and is on each of the `days` in one of the ways that
/// are `enough`. The words of a day may as well be some of its own.
fn fits(item: &Item, telling: &BTreeSet<String>, days: &[Day], enough: &[On]) -> bool {
    let known = item_words(item);
    let on = |day: &Day| match item {
        Item::Event(event) => enough.contains(&day.has(event)),
        Item::Email { .. } => false,
    };
    telling.is_subset(&known) && (days.iter()).all(|day| day.words.is_subset(&known) || on(day))
}

fn series(item: &Item) -> Option<&Series> {
    match item {
        Item::Event(event) => Some(&event.series),
        Item::Email { .. } => None,
    }
}

/// Those of `words` that may tell one thing from another: neither the kind of thing, nor what is done
/// with it, nor words that only join others.
fn telling_words(words: BTreeSet<String>, step: &Step) -> BTreeSet<String> {
    let kinds = &TOOL_FACTS.accounts.kinds[&step.rule.nature];
    let people = &TOOL_FACTS.people;
    let common = |word: &String| {
        kinds.contains(word)
            || INTENT.matching.undistinguishing_words.contains(word)
            || people.determiners.contains(word)
            || people.end.contains(word)
            || people.join.contains(word)
            || people.anybody.contains(word)
            || people.introduce[&step.rule.nature].contains(word)
            || PERMISSIONS.intent.operations.contains_key(word)
            || means(&step.rule.forbidden_by, word)
    };
    words.into_iter().filter(|word| !common(word)).collect()
}

fn item_words(item: &Item) -> BTreeSet<String> {
    let of = |text: &str, people: &[&Person]| {
        let mut words = words(text);
        words.extend(people.iter().flat_map(|person| all_words(person)));
        words
    };
    match item {
        Item::Email { subject, sender } => of(subject, &[sender]),
        Item::Event(event) => {
            let people: Vec<&Person> = event.guests.iter().chain(&event.organizer).collect();
            of(&event.title, &people)
        }
    }
}

/// The words for what `step` is about: whom it reaches, what it acts on, and for whom and what it writes.
fn step_words(step: &Step, account: &Account) -> BTreeSet<String> {
    let mut all: BTreeSet<String> = step.people.iter().flat_map(all_words).collect();
    all.extend(step.acts_on.iter().flat_map(|on| item_words(&on.item)));
    for (line, value) in &step.lines {
        match line {
            Line::To | Line::Cc | Line::Bcc => {
                let written = value.split(", ").map(|address| account.person(address));
                all.extend(written.flat_map(|person| all_words(&person)));
            }
            Line::Title => all.extend(words(value)),
            // Of an email that goes out I am asked: what I forbid may be a part of it alone.
            Line::Subject if step.people.is_empty() => all.extend(words(value)),
            _ => {}
        }
    }
    all
}

enum Forbids {
    This,
    /// It may be about this step.
    Perhaps,
    Another,
}

fn forbids(
    exclusion: &Exclusion,
    step: &Step,
    account: &Account,
    requests: &[Candidate],
) -> Forbids {
    let verb = exclusion.operation.trim().to_lowercase();
    if !means(&step.rule.asked_by, &verb) && !means(&step.rule.forbidden_by, &verb) {
        // The model may use any word here. A known one that is not about this step means another.
        let known = PERMISSIONS.intent.operations.contains_key(&verb);
        return if known {
            Forbids::Another
        } else {
            Forbids::Perhaps
        };
    }
    let telling = telling_words(words(&exclusion.target), step);
    let this = if telling.is_empty() {
        // "Don't send it": the one at hand, unless I ask for another just like it.
        let same = |request: &Candidate| means(&step.rule.asked_by, &request.operation);
        !requests.iter().any(same)
    } else {
        !telling.is_disjoint(&step_words(step, account))
    };
    // "Decline Ana's invitation" forbids nothing when that is the answer.
    let answer = step.answer.unwrap_or_default();
    if this && exclusion.forbids_beside(answer) {
        return Forbids::This;
    }
    if !this && names_only_others(exclusion, &telling, step) {
        return Forbids::Another;
    }
    Forbids::Perhaps
}

/// Whether what I forbid is about people, and about none that `step` reaches.
fn names_only_others(exclusion: &Exclusion, telling: &BTreeSet<String>, step: &Step) -> bool {
    let nature = &step.rule.nature;
    let names = read(&exclusion.evidence, nature, &exclusion.operation, true).names;
    let near = |name: &Name| step.people.iter().any(|person| name.is_near(person));
    let of_people = |word: &String| names.iter().any(|name| name.has(word));
    !names.is_empty()
        && names.iter().all(|name| name.sure && !near(name))
        && !telling.is_empty()
        && telling.iter().all(of_people)
}

#[cfg(test)]
mod tests;
