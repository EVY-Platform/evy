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
}
