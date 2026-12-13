//! Small text formatters shared by the views. Labels, cutoffs and formats come from the
//! `formatting` section of `config/desktop.json`; times are UTC.

use std::time::Duration;

use chrono::{DateTime, Datelike as _, Utc};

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

fn utc(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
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
    let date = utc(ms);
    // `month0` is 0 for January, the first label.
    let month = &f.months[date.month0() as usize];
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
    utc(ms).format(&formatting().clock).to_string()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times() {
        let now = 1_796_995_805_042;
        assert_eq!(relative_time(now - 5_000, now), "now");
        assert_eq!(relative_time(now - 5 * 60_000, now), "5m");
        assert_eq!(relative_time(now - 3 * 3_600_000, now), "3h");
        assert_eq!(relative_time(now - 2 * 86_400_000, now), "2d");
        assert_eq!(relative_time(now - 30 * 86_400_000, now), "Nov 11");
        assert_eq!(relative_time(now + 5_000, now), "now");
        assert_eq!(ago(now - 12_000, now), "12s ago");
        assert_eq!(clock(now), "13:30:05");
    }

    #[test]
    fn numbers() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234), "1,234");
        assert_eq!(thousands(65_536), "65,536");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(duration_ms(850), "850 ms");
        assert_eq!(duration_ms(2_400), "2.4 s");
    }
}
