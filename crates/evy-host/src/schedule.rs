//! Host-owned schedules use wall-clock recurrence in an IANA time zone, with UTC occurrence keys.

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, LocalResult, NaiveDateTime, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::contracts::SCHEDULES;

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Recurrence {
    pub frequency: Frequency,
    /// ISO local calendar time with no offset, e.g. 2026-12-13T09:00.
    pub start_local: String,
    pub timezone: String,
}

impl Recurrence {
    fn parsed(&self) -> Result<(NaiveDateTime, Tz)> {
        let start = SCHEDULES
            .start_formats
            .iter()
            .find_map(|fmt| NaiveDateTime::parse_from_str(&self.start_local, fmt).ok())
            .context("start_local must be a local ISO date and time, e.g. 2026-12-13T09:00")?;
        let zone: Tz = self.timezone.parse().context("unknown IANA time zone")?;
        ensure!(
            self.frequency != Frequency::Once
                || zone.from_local_datetime(&start) != LocalResult::None,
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
                let instant = zone
                    .from_local_datetime(&start)
                    .earliest()
                    .context("invalid one-time occurrence")?
                    .timestamp_millis();
                return Ok((instant > after_ms).then_some(instant));
            }
            recurring => Duration::hours(
                *SCHEDULES
                    .interval_hours
                    .get(&recurring)
                    .context("no interval for this frequency")?,
            ),
        };
        let start_ms = start.and_utc().timestamp_millis();
        let interval_ms = interval.num_milliseconds();
        // Every IANA offset lies strictly inside the offset bound. This bounds the search across a
        // fall-back even when the next physical instant has an earlier local clock reading.
        let offset_bound = Duration::hours(SCHEDULES.offset_bound_hours).num_milliseconds();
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
            let Some(local) = DateTime::<Utc>::from_timestamp_millis(local_ms) else {
                break;
            };
            let candidates = zone.from_local_datetime(&local.naive_utc());
            let repeated = match self.frequency {
                Frequency::Hourly => candidates.latest(),
                _ => None,
            };
            for instant in [candidates.earliest(), repeated].into_iter().flatten() {
                let due = instant.timestamp_millis();
                if due > after_ms && best.is_none_or(|previous| due < previous) {
                    best = Some(due);
                }
            }
            n += 1;
        }
        Ok(best)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Removed,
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
        SCHEDULES.prompt(&crate::record::format_utc_ms(self.due_ms), text)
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
        invalid: Invalid,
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
        nonlocal_start: String,
        local_start: String,
        zone: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/schedule.json")).unwrap()
    });

    fn millis(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis()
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
        let mut r = rule(Frequency::Daily, &i.nonlocal_start);
        assert!(r.validate().is_err());
        r.start_local = i.local_start.clone();
        r.timezone = i.zone.clone();
        assert!(r.validate().is_err());
    }

    fn golden() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../config/fixtures/host/compat/schedules.json"
        ))
        .unwrap()
    }

    /// Recurrence semantics, prompt text and serialized forms recorded at the starting revision
    /// (`config/fixtures/host/compat/schedules.json`).
    #[test]
    fn schedule_semantics_match_the_recorded_values() {
        let golden = golden();
        assert_eq!(
            serde_json::to_value(Frequency::ALL).unwrap(),
            golden["recurrence_strings"]
        );
        assert_eq!(
            serde_json::to_value([
                ScheduleStatus::Active,
                ScheduleStatus::Paused,
                ScheduleStatus::Removed
            ])
            .unwrap(),
            golden["status_strings"]
        );
        for state in golden["run_state_serde"].as_array().unwrap() {
            let parsed: RunState = serde_json::from_value(state.clone()).unwrap();
            assert_eq!(&serde_json::to_value(&parsed).unwrap(), state);
        }
        for case in golden["scheduled_prompt_text"]["cases"].as_array().unwrap() {
            let occurrence: Occurrence =
                serde_json::from_value(case["occurrence"].clone()).unwrap();
            assert_eq!(
                occurrence.prompt_text(case["text"].as_str().unwrap()),
                case["output"]
            );
        }
        let zone = golden["inputs"]["time_zone"].as_str().unwrap();
        for case in golden["accepted_datetime_formats"]["cases"]
            .as_array()
            .unwrap()
        {
            let once = Recurrence {
                frequency: Frequency::Once,
                start_local: case["input"].as_str().unwrap().into(),
                timezone: zone.into(),
            };
            assert_eq!(once.validate().is_ok(), case["accepted"], "{case}");
            let next = once.next_after(0).ok().flatten();
            assert_eq!(
                serde_json::json!(next),
                case["once_next_after_0_ms"],
                "{case}"
            );
        }
        for case in golden["zone_validation"].as_array().unwrap() {
            let daily = Recurrence {
                frequency: Frequency::Daily,
                start_local: golden["inputs"]["start_local"].as_str().unwrap().into(),
                timezone: case["zone"].as_str().unwrap().into(),
            };
            assert_eq!(daily.validate().is_ok(), case["accepted"], "{case}");
        }
        let chains = golden["next_occurrence"]
            .as_object()
            .unwrap()
            .iter()
            .chain(golden["dst_cases"].as_object().unwrap())
            .filter(|(_, case)| case.get("chain").is_some());
        for (name, case) in chains {
            let recurrence: Recurrence =
                serde_json::from_value(case["recurrence"].clone()).unwrap();
            for step in case["chain"].as_array().unwrap() {
                let next = recurrence
                    .next_after(step["after_ms"].as_i64().unwrap())
                    .unwrap();
                assert_eq!(serde_json::json!(next), step["next_ms"], "{name}: {step}");
            }
        }
        for sample in golden["serialized_samples"].as_object().unwrap().values() {
            let round_trip = if sample.get("revision").is_some() {
                serde_json::to_value(serde_json::from_value::<Schedule>(sample.clone()).unwrap())
            } else if sample.get("state").is_some() {
                serde_json::to_value(serde_json::from_value::<Run>(sample.clone()).unwrap())
            } else {
                serde_json::to_value(serde_json::from_value::<Occurrence>(sample.clone()).unwrap())
            };
            assert_eq!(&round_trip.unwrap(), sample);
        }
    }

    /// Generated recurrences (every frequency, a start in the fixture's years, any IANA zone)
    /// asked for the occurrence after any instant, the extremes included. Sizes are `schedules`
    /// in `config/fixtures/host/properties.json`.
    mod properties {
        use chrono::{NaiveDate, Offset as _, TimeZone as _};
        use proptest::prelude::*;
        use proptest::sample::select;

        use super::{DateTime, Deserialize, Duration, Frequency, LazyLock, Recurrence, SCHEDULES};
        use super::{NaiveDateTime, Tz, Utc};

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
        type Case = (Recurrence, NaiveDateTime, Tz, i64);

        fn year_start_ms(year: i32) -> i64 {
            NaiveDate::from_yo_opt(year, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis()
        }

        fn naive(ms: i64) -> NaiveDateTime {
            DateTime::from_timestamp_millis(ms).unwrap().naive_utc()
        }

        fn recurrence(frequency: Frequency, start: NaiveDateTime, zone: Tz) -> Recurrence {
            Recurrence {
                frequency,
                start_local: start.format(&SCHEDULES.start_formats[0]).to_string(),
                timezone: zone.name().to_owned(),
            }
        }

        /// A frequency, a zone and an instant in the fixture's years.
        fn basics() -> impl Strategy<Value = (Frequency, Tz, i64)> {
            let [first, last] = PX.years;
            (
                select(Frequency::ALL.to_vec()),
                select(chrono_tz::TZ_VARIANTS.to_vec()),
                year_start_ms(first)..year_start_ms(last + 1),
            )
        }

        /// Any start, asked after the extremes, any instant, near the start or near the last
        /// instant chrono represents.
        fn anywhere() -> impl Strategy<Value = Case> {
            basics().prop_flat_map(|(frequency, zone, start_ms)| {
                let start = naive(start_ms);
                let near = Duration::days(PX.near_days).num_milliseconds();
                let last = DateTime::<Utc>::MAX_UTC.timestamp_millis();
                let after = prop_oneof![
                    Just(i64::MIN),
                    Just(i64::MAX),
                    any::<i64>(),
                    start_ms - near..start_ms + near,
                    last - near..=last,
                ];
                (
                    Just(recurrence(frequency, start, zone)),
                    Just(start),
                    Just(zone),
                    after,
                )
            })
        }

        /// `zone`'s UTC offset at `ms`, in milliseconds.
        fn offset(zone: Tz, ms: i64) -> i64 {
            let fixed = zone.offset_from_utc_datetime(&naive(ms)).fix();
            Duration::seconds(i64::from(fixed.local_minus_utc())).num_milliseconds()
        }

        /// The first instant after `from`, within the window, whose offset differs from the one
        /// at `from`, with the offsets before and after it (bisected).
        fn clock_change(zone: Tz, from: i64) -> Option<(i64, i64, i64)> {
            let before = offset(zone, from);
            let mut low = from;
            let mut high = from + Duration::days(PX.window_days).num_milliseconds();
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
                    let span = Duration::hours(*hours.unwrap_or(&SCHEDULES.offset_bound_hours));
                    let lead = lead % (2 * span.num_milliseconds()).unsigned_abs();
                    let Some((change, before, after)) = clock_change(zone, probe) else {
                        let start = naive(probe);
                        return (recurrence(frequency, start, zone), start, zone, probe);
                    };
                    // The change read on the old and on the new clock bounds the local times it
                    // skips (forward) or repeats (back).
                    let (old, new) = (change + before, change + after);
                    let width = (old - new).unsigned_abs();
                    let local = old.min(new) + i64::try_from(into % width).unwrap();
                    let start = naive(local) - Duration::weeks(weeks);
                    let asked = change - i64::try_from(lead).unwrap();
                    (recurrence(frequency, start, zone), start, zone, asked)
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
            start: NaiveDateTime,
            zone: Tz,
            due: i64,
        ) -> Result<(), TestCaseError> {
            let local = DateTime::from_timestamp_millis(due)
                .unwrap()
                .with_timezone(&zone)
                .naive_local();
            let since = (local - start).num_milliseconds();
            match SCHEDULES.interval_hours.get(&recurrence.frequency) {
                None => prop_assert_eq!(since, 0),
                Some(&hours) => {
                    let interval = Duration::hours(hours).num_milliseconds();
                    prop_assert!(since >= 0 && since % interval == 0, "{local} from {start}");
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
                    NaiveDateTime::parse_from_str(&recurrence.start_local, format).ok(),
                    Some(start)
                );
                let next = recurrence.next_after(after);
                prop_assert_eq!(next.is_err(), recurrence.validate().is_err());
                if let Ok(Some(due)) = next {
                    prop_assert!(due > after);
                    on_the_local_grid(&recurrence, start, zone, due)?;
                    let again = recurrence.next_after(due);
                    prop_assert!(again.is_ok(), "{again:?}");
                    if let Ok(Some(later)) = again {
                        prop_assert!(later > due);
                        on_the_local_grid(&recurrence, start, zone, later)?;
                    }
                }
            }
        }
    }
}
