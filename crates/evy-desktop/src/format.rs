//! Small text formatters shared by the views. Labels, cutoffs and formats come from the
//! `formatting` section of `config/desktop.json`; times are UTC.

use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::settings::{AgeUnit, FormattingSettings, desktop};

fn formatting() -> &'static FormattingSettings {
    &desktop().formatting
}

/// Whole seconds from `ms` to `now_ms`; zero for a time in the future.
fn age_secs(ms: i64, now_ms: i64) -> u64 {
    let elapsed = u64::try_from(now_ms.saturating_sub(ms)).unwrap_or_default();
    Duration::from_millis(elapsed).as_secs()
}

/// The largest age unit that fits in `secs` (the smallest unit when none does), and its count.
fn age_unit(secs: u64) -> (&'static AgeUnit, u64) {
    let units = &formatting().age.units;
    let unit = units
        .iter()
        .rev()
        .find(|u| u.secs <= secs)
        .unwrap_or(&units[0]);
    (unit, secs / unit.secs)
}

/// The instant `ms`, or the Unix epoch outside the instants jiff represents (years -9999 to 9999).
fn utc(ms: i64) -> Timestamp {
    Timestamp::from_millisecond(ms).unwrap_or_default()
}

/// Compact age for the sidebar ("now", "5m", "3h", "2d"), then the UTC date ("Dec 3").
pub fn relative_time(ms: i64, now_ms: i64) -> String {
    let secs = age_secs(ms, now_ms);
    if secs >= formatting().age.compact_date_after_secs {
        return short_date(ms);
    }
    let (unit, n) = age_unit(secs);
    unit.compact.replace("{n}", &n.to_string())
}

/// Month label and day of the month ("Dec 3", UTC).
pub fn short_date(ms: i64) -> String {
    let f = formatting();
    let date = TimeZone::UTC.to_datetime(utc(ms));
    // `month` is 1 for January, the first label.
    let month = &f.months[date.month() as usize - 1];
    f.short_date
        .replace("{month}", month)
        .replace("{day}", &date.day().to_string())
}

/// Age for the debug panel: "12s ago", "5m ago", "3h ago", "2d ago".
pub fn ago(ms: i64, now_ms: i64) -> String {
    let (unit, n) = age_unit(age_secs(ms, now_ms));
    unit.verbose.replace("{n}", &n.to_string())
}

/// UTC wall-clock time (`HH:MM:SS`), for timestamps in the debug panel and the log.
pub fn clock(ms: i64) -> String {
    utc(ms).strftime(&formatting().clock).to_string()
}

/// `13:30:05Z · 2m ago`.
pub fn timestamp(ms: i64, now_ms: i64) -> String {
    formatting()
        .timestamp
        .replace("{clock}", &clock(ms))
        .replace("{ago}", &ago(ms, now_ms))
}

/// First characters of a host ID.
pub fn short_id(id: &str) -> &str {
    evy_host::config::short_id(id)
}

/// Digits grouped from the right (`1,234`).
pub fn thousands(n: u64) -> String {
    let grouping = &formatting().thousands;
    let digits = n.to_string();
    let mut out = String::with_capacity(
        digits.len() + digits.len() / grouping.group * grouping.separator.len(),
    );
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(grouping.group) {
            out.push_str(&grouping.separator);
        }
        out.push(ch);
    }
    out
}

/// Milliseconds as "850 ms" or, from the seconds threshold on, "2.4 s".
pub fn duration_ms(ms: u64) -> String {
    let f = &formatting().duration;
    if ms < f.seconds_from_ms {
        f.millis.replace("{n}", &ms.to_string())
    } else {
        let secs = Duration::from_millis(ms).as_secs_f64();
        f.seconds
            .replace("{n}", &format!("{secs:.*}", f.seconds_decimals))
    }
}

/// Time left until a deadline, in whole seconds rounded up: "1 min 45 s", "45 s"; "0 s" once it
/// has passed.
pub fn countdown(ms_left: i64) -> String {
    let f = &formatting().countdown;
    let left = Duration::from_millis(u64::try_from(ms_left).unwrap_or_default());
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    if secs < f.minute_secs {
        return f.seconds.replace("{s}", &secs.to_string());
    }
    f.minutes
        .replace("{m}", &(secs / f.minute_secs).to_string())
        .replace("{s}", &(secs % f.minute_secs).to_string())
}

/// Text from a runtime made safe to read: line breaks and tabs stay, every other control
/// character and every invisible formatting character (zero-width spaces and joiners, direction
/// marks, embeddings, overrides and isolates, the byte order mark) is shown as its escaped code
/// point, so nothing in a command or a diff can hide or reorder what is displayed.
pub fn escape_controls(text: &str) -> String {
    let template = &formatting().escaped_char;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) {
            out.push_str(&template.replace("{hex}", &format!("{:x}", u32::from(c))));
        } else {
            out.push(c);
        }
    }
    out
}

fn is_hidden(c: char) -> bool {
    match c {
        '\n' | '\t' => false,
        '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}'
        | '\u{feff}' => true,
        c => c.is_control(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// Expected values (`config/fixtures/desktop/format.json`).
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        now_ms: i64,
        relative_time: Vec<Age>,
        ago: Age,
        clock: String,
        thousands: Vec<Thousands>,
        duration_ms: Vec<Millis>,
        countdown: Vec<Countdown>,
        escape_controls: Vec<Escape>,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Countdown {
        ms_left: i64,
        expected: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Escape {
        text: String,
        expected: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Age {
        age_ms: i64,
        expected: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Thousands {
        n: u64,
        expected: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Millis {
        ms: u64,
        expected: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/desktop/format.json")).unwrap()
    });

    #[test]
    fn relative_times() {
        let now = FX.now_ms;
        for case in &FX.relative_time {
            assert_eq!(
                relative_time(now - case.age_ms, now),
                case.expected,
                "{} ms ago",
                case.age_ms
            );
        }
        assert_eq!(ago(now - FX.ago.age_ms, now), FX.ago.expected);
        assert_eq!(clock(now), FX.clock);
    }

    #[test]
    fn numbers() {
        for case in &FX.thousands {
            assert_eq!(thousands(case.n), case.expected);
        }
        for case in &FX.duration_ms {
            assert_eq!(duration_ms(case.ms), case.expected);
        }
        for case in &FX.countdown {
            assert_eq!(
                countdown(case.ms_left),
                case.expected,
                "{} ms",
                case.ms_left
            );
        }
    }

    #[test]
    fn control_characters_are_shown_escaped() {
        for case in &FX.escape_controls {
            assert_eq!(
                escape_controls(&case.text),
                case.expected,
                "{:?}",
                case.text
            );
        }
    }
}
