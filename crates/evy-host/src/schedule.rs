//! Host-owned schedules use wall-clock recurrence in an IANA time zone, with UTC occurrence keys.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone, TimeZoneDatabase};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::contracts::{fill, load, placeholders, wire_name};

const SCHEDULES_JSON: &str = include_str!("../../../config/contracts/schedules.json");
pub(crate) static SCHEDULES: LazyLock<SchedulesContract> = LazyLock::new(|| {
    load(
        ("config/contracts/schedules.json", SCHEDULES_JSON),
        SchedulesContract::validate,
    )
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SchedulesContract {
    /// The user text a scheduled turn sends: `{due}` (UTC) and the task `{text}`.
    pub prompt_template: String,
    /// Accepted `start_local` formats, tried in order, in jiff's `strptime` syntax.
    pub start_formats: Vec<String>,
    pub interval_hours: BTreeMap<Frequency, i64>,
    /// Every IANA offset lies strictly inside this bound.
    pub offset_bound_hours: i64,
}

impl SchedulesContract {
    fn validate(&self) -> Result<()> {
        placeholders(&self.prompt_template, &["due", "text"])?;
        ensure!(!self.start_formats.is_empty(), "no start formats");
        for format in &self.start_formats {
            let written = DateTime::default().strftime(format).to_string();
            ensure!(
                DateTime::strptime(format, written).is_ok(),
                "start format {format:?} is not one jiff can read back"
            );
        }
        for frequency in Frequency::ALL {
            let step = self.interval_hours.get(&frequency);
            match frequency {
                Frequency::Once => ensure!(step.is_none(), "once has no interval"),
                _ => ensure!(
                    step.is_some_and(|h| *h > 0),
                    "{} needs a positive interval",
                    wire_name(&frequency)
                ),
            }
        }
        ensure!(self.offset_bound_hours > 0, "offset bound must be positive");
        Ok(())
    }

    fn prompt(&self, due: &str, text: &str) -> String {
        // The task text goes last, so braces in it are never read as placeholders.
        fill(&self.prompt_template, &[("due", due), ("text", text)])
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Frequency {
    Once,
    Hourly,
    Daily,
    Weekly,
}

impl Frequency {
    pub const ALL: [Frequency; 4] = [
        Frequency::Once,
        Frequency::Hourly,
        Frequency::Daily,
        Frequency::Weekly,
    ];
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Recurrence {
    pub frequency: Frequency,
    /// ISO local calendar time with no offset, e.g. 2026-12-13T09:00.
    pub start_local: String,
    pub timezone: String,
}

impl Recurrence {
    fn parsed(&self) -> Result<(DateTime, TimeZone)> {
        let start = SCHEDULES
            .start_formats
            .iter()
            .find_map(|fmt| DateTime::strptime(fmt, &self.start_local).ok())
            .context("start_local must be a local ISO date and time, e.g. 2026-12-13T09:00")?;
        let zone = time_zone(&self.timezone).context("unknown IANA time zone")?;
        ensure!(
            self.frequency != Frequency::Once || instants(&zone, start).is_some(),
            "the requested local time does not exist in this time zone"
        );
        Ok((start, zone))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.parsed().map(|_| ())
    }

    /// Earliest UTC instant strictly later than `after_ms`. Nonexistent recurring wall times are
    /// skipped. Hourly schedules visit both instants in a repeated hour. Other rules use the first.
    pub(crate) fn next_after(&self, after_ms: i64) -> Result<Option<i64>> {
        let (start, zone) = self.parsed()?;
        let interval = match self.frequency {
            Frequency::Once => {
                let (instant, _) = instants(&zone, start).context("invalid one-time occurrence")?;
                return Ok((instant > after_ms).then_some(instant));
            }
            recurring => SignedDuration::from_hours(
                *SCHEDULES
                    .interval_hours
                    .get(&recurring)
                    .context("no interval for this frequency")?,
            ),
        };
        let start_ms = naive_ms(start);
        let interval_ms = interval.as_millis() as i64;
        // Every IANA offset lies strictly inside the offset bound. This bounds the search across a
        // fall-back even when the next physical instant has an earlier local clock reading.
        let offset_bound =
            SignedDuration::from_hours(SCHEDULES.offset_bound_hours).as_millis() as i64;
        let mut n = after_ms
            .saturating_sub(offset_bound)
            .saturating_sub(start_ms)
            .max(0)
            / interval_ms;
        let mut best: Option<i64> = None;
        while let Some(local_ms) = n
            .checked_mul(interval_ms)
            .and_then(|delta| start_ms.checked_add(delta))
        {
            if best.is_some_and(|due| local_ms.saturating_sub(offset_bound) >= due) {
                break;
            }
            let Some(local) = naive(local_ms) else {
                break;
            };
            let candidates = instants(&zone, local);
            let repeated = match self.frequency {
                Frequency::Hourly => candidates.map(|(_, latest)| latest),
                _ => None,
            };
            for due in [candidates.map(|(earliest, _)| earliest), repeated]
                .into_iter()
                .flatten()
            {
                if due > after_ms && best.is_none_or(|previous| due < previous) {
                    best = Some(due);
                }
            }
            n += 1;
        }
        Ok(best)
    }
}

/// The IANA zone named exactly `name` (case included) in the time zone database bundled into the
/// binary, so every host reads the same rules whatever its system has installed.
pub(crate) fn time_zone(name: &str) -> Option<TimeZone> {
    TimeZoneDatabase::bundled()
        .get(name)
        .ok()
        .filter(|zone| zone.iana_name() == Some(name))
}

/// The earlier and later instants (Unix milliseconds) whose reading on `zone`'s clock is `local`:
/// the same one unless the clocks went back over it, none if they skipped it.
fn instants(zone: &TimeZone, local: DateTime) -> Option<(i64, i64)> {
    let ambiguous = zone.to_ambiguous_timestamp(local);
    if matches!(ambiguous.offset(), AmbiguousOffset::Gap { .. }) {
        return None;
    }
    let earlier = ambiguous.earlier().ok()?.as_millisecond();
    Some((earlier, ambiguous.later().ok()?.as_millisecond()))
}

/// `local` read as a UTC clock, in Unix milliseconds rounded down.
fn naive_ms(local: DateTime) -> i64 {
    let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
    local.duration_since(epoch).as_nanos().div_euclid(1_000_000) as i64
}

/// The UTC clock reading at `ms`, if it lies within the years jiff represents.
fn naive(ms: i64) -> Option<DateTime> {
    let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
    epoch.checked_add(SignedDuration::from_millis(ms)).ok()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Schedule {
    pub id: String,
    /// Globally unique ID of the immutable revision event.
    pub version: String,
    pub revision: u64,
    pub status: ScheduleStatus,
    pub recurrence: Recurrence,
    pub prompt: String,
    /// The conversation that owns the schedule and receives its replies.
    pub conversation_id: String,
    /// Inclusive lower bound for occurrences under this version (including a resume).
    pub effective_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Occurrence {
    pub schedule_id: String,
    pub due_ms: i64,
    pub manual_id: Option<String>,
}

impl Occurrence {
    /// A regular occurrence, as opposed to a manual run.
    pub fn due(schedule_id: &str, due_ms: i64) -> Self {
        Self {
            schedule_id: schedule_id.to_owned(),
            due_ms,
            manual_id: None,
        }
    }

    pub(crate) fn prompt_text(&self, text: &str) -> String {
        SCHEDULES.prompt(&crate::utc::format_utc_ms(self.due_ms), text)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Requested,
    Started,
    Completed { turn_id: String },
    Failed { error: String },
    Interrupted,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    pub occurrence: Occurrence,
    pub version: String,
    pub state: RunState,
    /// When the state was recorded. Nothing reads it yet; records carry no other wall time.
    pub at_ms: i64,
    pub host: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunEvent {
    pub id: String,
    #[serde(flatten)]
    pub run: Run,
}

#[cfg(test)]
mod tests;
