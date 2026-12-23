//! Milliseconds since the Unix epoch as UTC text.

/// `ms` since the epoch as RFC 3339 UTC with milliseconds, e.g. `2026-12-11T09:30:05.042Z`
/// (Pi session files, logs).
pub fn format_utc_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let milli = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Howard Hinnant's days-to-civil algorithm (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct UtcCase {
        ms: i64,
        output: String,
    }

    #[test]
    fn utc_formatting() {
        let cases: Vec<UtcCase> =
            serde_json::from_str(include_str!("../../../config/fixtures/host/utc.json")).unwrap();
        for case in cases {
            assert_eq!(format_utc_ms(case.ms), case.output, "{}", case.ms);
        }
    }

    /// `format_utc_ms` against jiff over generated instants. Sizes are `timestamps` in
    /// `config/fixtures/host/properties.json`.
    mod properties {
        use std::sync::LazyLock;

        use jiff::SignedDuration;
        use jiff::civil::DateTime;
        use proptest::prelude::*;

        use super::{Deserialize, format_utc_ms};

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Sizes {
            cases: u32,
            /// The years RFC 3339 can write: four digits, no sign.
            years: [i32; 2],
        }

        static PX: LazyLock<Sizes> = LazyLock::new(|| {
            let all: serde_json::Value = serde_json::from_str(include_str!(
                "../../../config/fixtures/host/properties.json"
            ))
            .unwrap();
            serde_json::from_value(all["timestamps"].clone()).unwrap()
        });

        fn epoch() -> DateTime {
            DateTime::new(1970, 1, 1, 0, 0, 0, 0).unwrap()
        }

        /// The UTC clock reading at `ms`, where jiff's civil times (years -9999 to 9999) reach.
        fn utc(ms: i64) -> Option<DateTime> {
            epoch().checked_add(SignedDuration::from_millis(ms)).ok()
        }

        fn millis(t: DateTime) -> i64 {
            t.duration_since(epoch()).as_millis() as i64
        }

        fn year_start_ms(year: i32) -> i64 {
            millis(DateTime::new(i16::try_from(year).unwrap(), 1, 1, 0, 0, 0, 0).unwrap())
        }

        /// The last millisecond of `year` (jiff has no year 10000 to start).
        fn year_end_ms(year: i32) -> i64 {
            let last = DateTime::new(i16::try_from(year).unwrap(), 12, 31, 23, 59, 59, 0);
            millis(last.unwrap()) + 999
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(PX.cases))]

            #[test]
            fn format_utc_ms_is_rfc3339_within_four_digit_years(
                ms in year_start_ms(PX.years[0])..=year_end_ms(PX.years[1]),
            ) {
                prop_assert_eq!(format_utc_ms(ms), format!("{:.3}Z", utc(ms).unwrap()));
            }

            /// Any `i64` formats without panicking. Wherever jiff can represent the clock
            /// reading, the fields are jiff's proleptic Gregorian ones; outside four-digit years
            /// the year is printed as a plain signed number padded to four characters, which is
            /// not RFC 3339.
            #[test]
            fn format_utc_ms_reads_jiffs_calendar_wherever_jiff_can(
                ms in prop_oneof![
                    Just(i64::MIN),
                    Just(i64::MAX),
                    any::<i64>(),
                    millis(DateTime::MIN)..=millis(DateTime::MAX),
                ],
            ) {
                let text = format_utc_ms(ms);
                if let Some(t) = utc(ms) {
                    let fields = format!(
                        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                        t.year(),
                        t.month(),
                        t.day(),
                        t.hour(),
                        t.minute(),
                        t.second(),
                        t.millisecond()
                    );
                    prop_assert_eq!(text, fields);
                }
            }
        }
    }
}
