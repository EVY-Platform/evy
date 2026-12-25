//! What is new at each call: the time, a record's id and a secret.

/// A fresh UUID v7 string (records, conversations, turns, `evy-<uuid>` session ids).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// A fresh, unpredictable secret (a token, an operation's key, a mark's value). Not
/// [`new_id`], which is ordered by time.
pub(crate) fn secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The time `at_ms` for a file's name, in UTC to the second: `20261226T101500Z`.
pub(crate) fn file_time(at_ms: i64) -> String {
    let text = evy_contracts::utc::format_utc_ms(at_ms);
    let seconds = text.split('.').next().unwrap_or(&text);
    let mut name: String = seconds.chars().filter(|c| !"-:".contains(*c)).collect();
    name.push('Z');
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_uuid_v7() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../config/fixtures/host/record.json"))
                .unwrap();
        let parsed = uuid::Uuid::parse_str(&new_id()).unwrap();
        assert_eq!(parsed.get_version_num(), fixture["uuid_version"]);
    }

    #[test]
    fn a_file_time_is_utc_to_the_second() {
        // 26 December 2026, 10:15:07.999 UTC.
        assert_eq!(file_time(1_798_280_107_999), "20261226T101507Z");
    }
}
