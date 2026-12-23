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
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `config/fixtures/host/schedule.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        timezone: String,
        fall_back: FallBack,
        spring_forward: SpringForward,
        starts: Starts,
        invalid: Invalid,
        prompt: PromptCase,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Starts {
        timezone: String,
        /// The first is far from any clock change.
        accepted: Vec<StartCase>,
        repeats: i64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StartCase {
        local: String,
        instant: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PromptCase {
        due: String,
        text: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FallBack {
        hourly_start: String,
        first_local: String,
        first: String,
        second: String,
        hourly_after_second: String,
        daily_next: String,
        weekly_next: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SpringForward {
        daily_start: String,
        daily_after: String,
        daily_next: String,
        weekly_start: String,
        weekly_after: String,
        weekly_next: String,
        gap_once: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Invalid {
        starts: Vec<String>,
        local_start: String,
        zones: Vec<String>,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/schedule.json")).unwrap()
    });

    #[test]
    fn templates_fill_in_order() {
        assert_eq!(
            SCHEDULES.prompt("2026-01-01T00:00:00.000Z", "say {due}"),
            "[EVY scheduled run, due 2026-01-01T00:00:00.000Z]\n\nsay {due}"
        );
    }

    fn millis(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn rule(frequency: Frequency, start_local: &str) -> Recurrence {
        Recurrence {
            frequency,
            start_local: start_local.into(),
            timezone: FX.timezone.clone(),
        }
    }

    #[test]
    fn fall_back_visits_both_instants_and_advances_strictly() {
        let f = &FX.fall_back;
        let r = rule(Frequency::Hourly, &f.hourly_start);
        let first = millis(&f.first);
        let second = millis(&f.second);
        assert_eq!(r.next_after(first - 1).unwrap(), Some(first));
        assert_eq!(r.next_after(first).unwrap(), Some(second));
        assert_eq!(r.next_after(second - 1).unwrap(), Some(second));
        assert_eq!(
            r.next_after(second).unwrap(),
            Some(millis(&f.hourly_after_second))
        );
        let one = rule(Frequency::Once, &f.first_local);
        assert_eq!(one.next_after(first).unwrap(), None);
    }

    #[test]
    fn daily_and_weekly_fire_once_each_when_clocks_go_back() {
        let f = &FX.fall_back;
        let first = millis(&f.first);
        let daily = rule(Frequency::Daily, &f.first_local);
        let weekly = rule(Frequency::Weekly, &f.first_local);
        assert_eq!(daily.next_after(first - 1).unwrap(), Some(first));
        assert_eq!(
            daily.next_after(first).unwrap(),
            Some(millis(&f.daily_next))
        );
        assert_eq!(
            weekly.next_after(first).unwrap(),
            Some(millis(&f.weekly_next))
        );
    }

    #[test]
    fn spring_gap_is_skipped_and_weekly_time_stays_local() {
        let s = &FX.spring_forward;
        let r = rule(Frequency::Daily, &s.daily_start);
        assert_eq!(
            r.next_after(millis(&s.daily_after)).unwrap(),
            Some(millis(&s.daily_next))
        );
        let sunday = rule(Frequency::Weekly, &s.weekly_start);
        assert_eq!(
            sunday.next_after(millis(&s.weekly_after)).unwrap(),
            Some(millis(&s.weekly_next))
        );
        assert!(rule(Frequency::Once, &s.gap_once).validate().is_err());
    }

    #[test]
    fn invalid_zone_or_nonlocal_time_is_rejected() {
        let i = &FX.invalid;
        assert!(rule(Frequency::Daily, &i.local_start).validate().is_ok());
        for start in &i.starts {
            let r = rule(Frequency::Daily, start);
            assert!(r.validate().is_err(), "{start}");
        }
        for zone in &i.zones {
            let mut r = rule(Frequency::Daily, &i.local_start);
            r.timezone = zone.clone();
            assert!(r.validate().is_err(), "{zone}");
        }
    }

    #[test]
    fn a_start_is_read_to_the_fraction_of_a_second_in_its_zone() {
        let starts = &FX.starts;
        for case in &starts.accepted {
            let mut once = rule(Frequency::Once, &case.local);
            once.timezone = starts.timezone.clone();
            let due = millis(&case.instant);
            assert_eq!(once.next_after(0).unwrap(), Some(due), "{}", case.local);
        }
    }

    #[test]
    fn a_recurring_schedule_starts_at_its_start_and_repeats_every_interval() {
        let starts = &FX.starts;
        let start = &starts.accepted[0];
        let first = millis(&start.instant);
        for frequency in Frequency::ALL {
            let mut r = rule(frequency, &start.local);
            r.timezone = starts.timezone.clone();
            assert_eq!(r.next_after(first - 1).unwrap(), Some(first));
            let Some(&hours) = SCHEDULES.interval_hours.get(&frequency) else {
                assert_eq!(r.next_after(first).unwrap(), None);
                continue;
            };
            let interval = SignedDuration::from_hours(hours).as_millis() as i64;
            for n in 0..starts.repeats {
                let due = first + n * interval;
                assert_eq!(r.next_after(due).unwrap(), Some(due + interval));
            }
        }
    }

    #[test]
    fn a_scheduled_prompt_says_when_it_was_due_and_keeps_the_text() {
        let case = &FX.prompt;
        let mut occurrence = Occurrence::due("s", millis(&case.due));
        for manual_id in [None, Some("m".to_owned())] {
            occurrence.manual_id = manual_id;
            let prompt = occurrence.prompt_text(&case.text);
            let (heading, text) = prompt.split_once("\n\n").unwrap();
            assert!(heading.contains(&case.due), "{heading}");
            assert_eq!(text, case.text);
        }
    }

    /// Generated recurrences (every frequency, a start in the fixture's years, any IANA zone)
    /// asked for the occurrence after any instant, the extremes included. Sizes are `schedules`
    /// in `config/fixtures/host/properties.json`.
    mod properties {
        use proptest::prelude::*;
        use proptest::sample::select;

        use super::super::{naive, naive_ms, time_zone};
        use super::{DateTime, Deserialize, Frequency, LazyLock, Recurrence, SCHEDULES};
        use super::{SignedDuration, TimeZone, TimeZoneDatabase, Timestamp};

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Sizes {
            cases: u32,
            /// First and last year a schedule may start in.
            years: [i32; 2],
            /// How far from the start, and from the last representable instant, `after` may lie.
            near_days: i64,
            /// How far ahead of a probe instant to look for a clock change.
            window_days: i64,
            /// Most weeks a schedule aimed at a clock change starts before it.
            weeks_back: i64,
        }

        static PX: LazyLock<Sizes> = LazyLock::new(|| {
            let all: serde_json::Value = serde_json::from_str(include_str!(
                "../../../config/fixtures/host/properties.json"
            ))
            .unwrap();
            serde_json::from_value(all["schedules"].clone()).unwrap()
        });

        /// A schedule, the local start it was written with, its zone and an instant to ask after.
        type Case = (Recurrence, DateTime, TimeZone, i64);

        fn year_start_ms(year: i32) -> i64 {
            naive_ms(DateTime::new(i16::try_from(year).unwrap(), 1, 1, 0, 0, 0, 0).unwrap())
        }

        fn local(ms: i64) -> DateTime {
            naive(ms).unwrap()
        }

        fn hours_ms(hours: i64) -> i64 {
            SignedDuration::from_hours(hours).as_millis() as i64
        }

        fn recurrence(frequency: Frequency, start: DateTime, zone: &TimeZone) -> Recurrence {
            Recurrence {
                frequency,
                start_local: start.strftime(&SCHEDULES.start_formats[0]).to_string(),
                timezone: zone.iana_name().unwrap().to_owned(),
            }
        }

        fn basics() -> impl Strategy<Value = (Frequency, TimeZone, i64)> {
            let [first, last] = PX.years;
            let zones: Vec<TimeZone> = TimeZoneDatabase::bundled()
                .available()
                .map(|name| time_zone(name.as_str()).unwrap())
                .collect();
            (
                select(Frequency::ALL.to_vec()),
                select(zones),
                year_start_ms(first)..year_start_ms(last + 1),
            )
        }

        /// Any start, asked after the extremes, any instant, near the start or near the last
        /// local time jiff represents.
        fn anywhere() -> impl Strategy<Value = Case> {
            basics().prop_flat_map(|(frequency, zone, start_ms)| {
                let start = local(start_ms);
                let near = hours_ms(24 * PX.near_days);
                let last = naive_ms(DateTime::MAX);
                let after = prop_oneof![
                    Just(i64::MIN),
                    Just(i64::MAX),
                    any::<i64>(),
                    start_ms - near..start_ms + near,
                    last - near..=last,
                ];
                (
                    Just(recurrence(frequency, start, &zone)),
                    Just(start),
                    Just(zone),
                    after,
                )
            })
        }

        /// `zone`'s UTC offset at `ms`, in milliseconds. Past the last instant jiff represents
        /// (late on 9999-12-30 UTC), the offset there.
        fn offset(zone: &TimeZone, ms: i64) -> i64 {
            let instant = Timestamp::from_millisecond(ms.min(Timestamp::MAX.as_millisecond()));
            i64::from(zone.to_offset(instant.unwrap()).seconds()) * 1000
        }

        /// The first instant after `from`, within the window, whose offset differs from the one
        /// at `from`, with the offsets before and after it (bisected).
        fn clock_change(zone: &TimeZone, from: i64) -> Option<(i64, i64, i64)> {
            let before = offset(zone, from);
            let mut low = from;
            let mut high = from + hours_ms(24 * PX.window_days);
            if offset(zone, high) == before {
                return None;
            }
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                if offset(zone, middle) == before {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            Some((high, before, offset(zone, high)))
        }

        /// A start whose local time falls in the stretch a clock change skips or repeats, a whole
        /// number of weeks before the change, asked a little before the change (within two
        /// intervals). Zones without a change in the window get the probe as their start.
        fn at_a_clock_change() -> impl Strategy<Value = Case> {
            (basics(), 0..=PX.weeks_back, any::<u64>(), any::<u64>()).prop_map(
                |((frequency, zone, probe), weeks, into, lead)| {
                    let hours = SCHEDULES.interval_hours.get(&frequency);
                    let span = hours_ms(*hours.unwrap_or(&SCHEDULES.offset_bound_hours));
                    let lead = lead % (2 * span).unsigned_abs();
                    let Some((change, before, after)) = clock_change(&zone, probe) else {
                        let start = local(probe);
                        return (recurrence(frequency, start, &zone), start, zone, probe);
                    };
                    // The change read on the old and on the new clock bounds the local times it
                    // skips (forward) or repeats (back).
                    let (old, new) = (change + before, change + after);
                    let width = (old - new).unsigned_abs();
                    let local_ms = old.min(new) + i64::try_from(into % width).unwrap();
                    let start = local(local_ms - hours_ms(7 * 24 * weeks));
                    let asked = change - i64::try_from(lead).unwrap();
                    (recurrence(frequency, start, &zone), start, zone, asked)
                },
            )
        }

        fn case() -> impl Strategy<Value = Case> {
            prop_oneof![anywhere(), at_a_clock_change()]
        }

        /// `due`, read on the schedule's local clock, is the start plus a whole number of
        /// intervals (none for a one-time schedule).
        fn on_the_local_grid(
            recurrence: &Recurrence,
            start: DateTime,
            zone: &TimeZone,
            due: i64,
        ) -> Result<(), TestCaseError> {
            let reading = local(due + offset(zone, due));
            let since = naive_ms(reading) - naive_ms(start);
            match SCHEDULES.interval_hours.get(&recurrence.frequency) {
                None => prop_assert_eq!(since, 0),
                Some(&hours) => {
                    let interval = hours_ms(hours);
                    prop_assert!(
                        since >= 0 && since % interval == 0,
                        "{reading} from {start}"
                    );
                }
            }
            Ok(())
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(PX.cases))]

            /// `next_after` never panics, fails only for a schedule that does not validate, and
            /// what it returns is later, on the local grid, and followed by a later occurrence
            /// or none. No bound on the gap: nonexistent local times are skipped.
            #[test]
            fn next_after_is_later_on_the_local_grid_and_advances(
                (recurrence, start, zone, after) in case(),
            ) {
                let format = &SCHEDULES.start_formats[0];
                prop_assert_eq!(
                    DateTime::strptime(format, &recurrence.start_local).ok(),
                    Some(start)
                );
                let next = recurrence.next_after(after);
                prop_assert_eq!(next.is_err(), recurrence.validate().is_err());
                if let Ok(Some(due)) = next {
                    prop_assert!(due > after);
                    on_the_local_grid(&recurrence, start, &zone, due)?;
                    let again = recurrence.next_after(due);
                    prop_assert!(again.is_ok(), "{again:?}");
                    if let Ok(Some(later)) = again {
                        prop_assert!(later > due);
                        on_the_local_grid(&recurrence, start, &zone, later)?;
                    }
                }
            }
        }
    }
}
