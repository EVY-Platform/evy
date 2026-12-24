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
    serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/schedule.json"
    ))
    .unwrap()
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

    use super::{DateTime, Deserialize, Frequency, LazyLock, Recurrence, SCHEDULES};
    use super::{SignedDuration, TimeZone, TimeZoneDatabase, Timestamp};
    use crate::schedule::{naive, naive_ms, time_zone};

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
            "../../../../config/fixtures/host/properties.json"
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
