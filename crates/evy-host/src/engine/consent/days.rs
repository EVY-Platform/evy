//! The days a request of mine names, and whether an event is on them.
//!
//! A day counts only when my words leave no doubt that I mean it. Any other stays words like the rest, so
//! a request with one is unclear. The words are `dates` in `config/contracts/tool-facts.json`.

use std::collections::BTreeSet;

use jiff::ToSpan as _;
use jiff::civil::{Date, Weekday};

use super::people::{Token, parts, strip_possessive, tokens};
use crate::engine::facts::contract::TOOL_FACTS;
use crate::engine::facts::listed::{Event, Series};

/// One day that I named.
pub(super) struct Day {
    /// The days it may be: "next Tuesday" is tomorrow for some, and a week later for others.
    dates: Vec<Date>,
    /// The words for it, which may as well be a title: "the Tuesday lunch".
    pub words: BTreeSet<String>,
}

/// A text in words, apart from the days in it.
pub(super) struct Dated {
    pub days: Vec<Day>,
    pub words: BTreeSet<String>,
}

/// Whether an event is on a day.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum On {
    Surely,
    Perhaps,
    Not,
}

impl Day {
    /// An event that repeats has one on each day that the words can mean, so for one of those they must
    /// mean a single day.
    pub(super) fn has(&self, event: &Event) -> On {
        match &event.series {
            Series::Whole => On::Perhaps,
            _ if !event.day().is_some_and(|day| self.dates.contains(&day)) => On::Not,
            Series::Part(_) if self.dates.len() > 1 => On::Perhaps,
            Series::Part(_) | Series::Single => On::Surely,
        }
    }
}

const COMMA: &str = ",";
const STOP: &str = ".";

/// Reads `text` as said on the day `today`. Without that, it names no day.
pub(super) fn read(text: &str, today: Option<Date>) -> Dated {
    let said: Vec<String> = (tokens(text).into_iter())
        .map(|token| match token {
            Token::Word(word) => {
                let word = word.to_lowercase();
                strip_possessive(&word).unwrap_or(&word).to_owned()
            }
            Token::Comma => COMMA.to_owned(),
            Token::Stop => STOP.to_owned(),
        })
        .collect();
    let said: Vec<&str> = said.iter().map(String::as_str).collect();
    let mut dated = Dated {
        days: Vec::new(),
        words: BTreeSet::new(),
    };
    let mut at = 0;
    while let Some(rest) = said.get(at..).filter(|rest| !rest.is_empty()) {
        let named = today
            .filter(|_| is_clear(&said[..at]))
            .and_then(|today| day(rest, today));
        let used = named.as_ref().map_or(1, |(_, used)| *used);
        let words = rest.iter().take(used).flat_map(|word| parts(word));
        if let Some((dates, _)) = named {
            let words = words.collect();
            dated.days.push(Day { dates, words });
        } else {
            dated.words.extend(words);
        }
        at += used;
    }
    dated
}

/// Whether a day after the words `before` is one I mean: not in "after Tuesday".
fn is_clear(before: &[&str]) -> bool {
    let joins = |word: &&&str| !TOOL_FACTS.people.determiners.contains(**word);
    let last = before.iter().rev().find(joins);
    last.is_none_or(|word| !TOOL_FACTS.dates.unclear_after.contains(*word))
}

/// The day that `said` begins with, and how many of its words name it.
fn day(said: &[&str], today: Date) -> Option<(Vec<Date>, usize)> {
    let dates = &TOOL_FACTS.dates;
    let (first, after) = said.split_first()?;
    if dates.today.contains(*first) {
        return Some((vec![today], 1));
    }
    if *first == dates.tomorrow {
        return Some((vec![today.tomorrow().ok()?], 1));
    }
    if let Some(weekday) = weekday(first) {
        // "Tuesday, the 5th of January", when that is a Tuesday.
        let fills =
            |word: &&&str| **word == COMMA || TOOL_FACTS.people.determiners.contains(**word);
        let gap = after.iter().take_while(fills).count();
        let same = |(date, _): &(Date, usize)| date.weekday() == weekday;
        if let Some((date, used)) = after.get(gap..).and_then(|on| date(on, today)).filter(same) {
            return Some((vec![date], 1 + gap + used));
        }
        let coming = today.nth_weekday(1, weekday).ok()?;
        let now = (today.weekday() == weekday).then_some(today);
        return Some((now.into_iter().chain([coming]).collect(), 1));
    }
    if *first == dates.next {
        let weekday = weekday(after.first()?)?;
        let coming = today.nth_weekday(1, weekday).ok()?;
        let monday = today.nth_weekday(1, Weekday::Monday).ok()?;
        let next_week = monday
            .checked_add(weekday.to_monday_zero_offset().days())
            .ok()?;
        let mut either = vec![coming, next_week];
        either.dedup();
        return Some((either, 2));
    }
    date(said, today).map(|(date, used)| (vec![date], used))
}

fn weekday(word: &str) -> Option<Weekday> {
    let at = TOOL_FACTS
        .dates
        .weekdays
        .iter()
        .position(|day| day == word)?;
    Weekday::from_monday_zero_offset(i8::try_from(at).ok()?).ok()
}

/// The date that `said` begins with, and how many of its words name it. Without a year it is the next
/// such day.
fn date(said: &[&str], today: Date) -> Option<(Date, usize)> {
    const ISO: &str = "%Y-%m-%d";
    let first = said.first()?;
    if let Ok(date) = Date::strptime(ISO, first) {
        return Some((date, 1));
    }
    let (day, month, used) = match said {
        [day, of, name, ..] if *of == TOOL_FACTS.dates.of => (number(day)?, month(name)?, 3),
        [one, two, ..] => match month(two) {
            Some(month) => (number(one)?, month, 2),
            None => (number(two)?, month(one)?, 2),
        },
        _ => return None,
    };
    let (gap, after) = match said.get(used..)? {
        [COMMA, after @ ..] => (1, after),
        after => (0, after),
    };
    let year = after.first().and_then(|word| year(word));
    let used = year.map_or(used, |_| used + gap + 1);
    let date = match year {
        Some(year) => Date::new(year, month, day).ok()?,
        None => (today.year()..=today.year().checked_add(1)?)
            .filter_map(|year| Date::new(year, month, day).ok())
            .find(|date| *date >= today)?,
    };
    Some((date, used))
}

fn month(word: &str) -> Option<i8> {
    let months = &TOOL_FACTS.dates.months;
    let at = months.iter().position(|names| names.contains(word))?;
    i8::try_from(at + 1).ok()
}

/// The day of a month: "5" or "5th".
fn number(word: &str) -> Option<i8> {
    let ends = &TOOL_FACTS.dates.ordinals;
    let bare = ends.iter().find_map(|end| word.strip_suffix(end.as_str()));
    bare.unwrap_or(word).parse().ok()
}

fn year(word: &str) -> Option<i16> {
    const DIGITS: usize = 4;
    if word.len() != DIGITS {
        return None;
    }
    word.parse().ok()
}
