//! Canonical history records: the append-only log that the store keeps and sync exchanges.
//!
//! - IDs are UUID v7 strings ([`new_id`]).
//! - Each conversation or turn record uses its entity ID. Each schedule revision and run
//!   transition has its own event ID, so independent hosts can append to the same occurrence.
//! - `origin` is the host ID of the host that created the record; `seq` is per origin, contiguous
//!   from 1.
//! - Turn order within a conversation: `completed_at_ms`, then `id`.

use anyhow::{Context, Result, bail};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::api::ToolActivity;
use crate::contracts::{RECORDS, wire_names};
use crate::runtime::RuntimeKind;
use crate::schedule::{Occurrence, RunEvent, Schedule};

/// A record body above this size (serialized JSON bytes) is rejected, so every stored record fits
/// in one sync frame (`max_body_bytes` in `config/contracts/records.json`).
pub fn max_body_bytes() -> usize {
    RECORDS.max_body_bytes
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub origin: String,
    pub seq: u64,
    pub kind: RecordKind,
    pub body: serde_json::Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    Conversation,
    Turn,
    Schedule,
    Run,
}

impl RecordKind {
    pub const ALL: [RecordKind; 4] = [
        RecordKind::Conversation,
        RecordKind::Turn,
        RecordKind::Schedule,
        RecordKind::Run,
    ];

    /// The value stored in `records.kind`: the variant's serde name.
    pub fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(RecordKind, &str); 4]> =
            LazyLock::new(|| wire_names(RecordKind::ALL));
        NAMES
            .iter()
            .find_map(|(kind, name)| (*kind == self).then_some(*name))
            .expect("every kind is named")
    }
}

impl std::str::FromStr for RecordKind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match RecordKind::ALL.into_iter().find(|kind| kind.as_str() == s) {
            Some(kind) => Ok(kind),
            None => bail!("unknown record kind {s:?}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationBody {
    pub id: String,
    pub title: String,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBody {
    pub id: String,
    pub conversation_id: String,
    /// The turn this one followed when it was admitted (recorded, not used for ordering yet).
    pub parent_turn_id: Option<String>,
    pub runtime: RuntimeKind,
    pub model: String,
    pub user_text: String,
    pub assistant_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_activity: Vec<ToolActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<Occurrence>,
    pub started_at_ms: i64,
    pub completed_at_ms: i64,
}

/// A decoded record body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordBody {
    Conversation(ConversationBody),
    Turn(TurnBody),
    Schedule(Schedule),
    Run(RunEvent),
}

impl RecordBody {
    pub fn id(&self) -> &str {
        match self {
            RecordBody::Conversation(c) => &c.id,
            RecordBody::Turn(t) => &t.id,
            RecordBody::Schedule(s) => &s.version,
            RecordBody::Run(e) => &e.id,
        }
    }

    pub fn to_value(&self) -> serde_json::Value {
        match self {
            RecordBody::Conversation(c) => serde_json::to_value(c),
            RecordBody::Turn(t) => serde_json::to_value(t),
            RecordBody::Schedule(s) => serde_json::to_value(s),
            RecordBody::Run(e) => serde_json::to_value(e),
        }
        .expect("record bodies always serialize")
    }
}

impl Record {
    /// Decode and validate the body: it must match `kind`, and its id must equal the record id.
    pub fn decode(&self) -> Result<RecordBody> {
        let body = match self.kind {
            RecordKind::Conversation => RecordBody::Conversation(
                serde_json::from_value(self.body.clone())
                    .with_context(|| format!("record {}: bad conversation body", self.id))?,
            ),
            RecordKind::Turn => RecordBody::Turn(
                serde_json::from_value(self.body.clone())
                    .with_context(|| format!("record {}: bad turn body", self.id))?,
            ),
            RecordKind::Schedule => RecordBody::Schedule(
                serde_json::from_value(self.body.clone()).context("invalid schedule event")?,
            ),
            RecordKind::Run => RecordBody::Run(
                serde_json::from_value(self.body.clone()).context("invalid run event")?,
            ),
        };
        if body.id() != self.id {
            bail!(
                "record {} carries a body with a different id ({})",
                self.id,
                body.id()
            );
        }
        Ok(body)
    }

    pub fn conversation(&self) -> Result<ConversationBody> {
        match self.decode()? {
            RecordBody::Conversation(c) => Ok(c),
            _ => bail!("expected a conversation for record {}", self.id),
        }
    }

    pub fn turn(&self) -> Result<TurnBody> {
        match self.decode()? {
            RecordBody::Turn(t) => Ok(t),
            _ => bail!("expected a turn for record {}", self.id),
        }
    }
}

/// A fresh UUID v7 string (records, conversations, turns, `evy-<uuid>` session ids).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Conversation title derived from its first prompt: first non-empty line, whitespace collapsed,
/// at most `max_chars` characters (ending in the contract's truncation marker). Empty input gives
/// the contract's untitled name.
pub fn title_from_prompt(text: &str, max_chars: usize) -> String {
    let max = max_chars.max(1);
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return RECORDS.untitled.clone();
    }
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut cut: String = collapsed.chars().take(max - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push_str(&RECORDS.truncation_marker);
    cut
}

/// `ms` since the epoch as RFC 3339 UTC with milliseconds, e.g. `2026-12-11T09:30:05.042Z`
/// (Pi session files, logs). No date crate needed.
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
    use super::*;

    fn turn(id: &str) -> TurnBody {
        TurnBody {
            id: id.into(),
            conversation_id: "c".into(),
            parent_turn_id: None,
            runtime: RuntimeKind::Pi,
            model: "m".into(),
            user_text: "u".into(),
            assistant_text: "a".into(),
            tool_activity: Vec::new(),
            scheduled: None,
            started_at_ms: 1,
            completed_at_ms: 2,
        }
    }

    #[test]
    fn decode_checks_kind_and_id() {
        let body = RecordBody::Turn(turn("t1"));
        let ok = Record {
            id: "t1".into(),
            origin: "o".into(),
            seq: 1,
            kind: RecordKind::Turn,
            body: body.to_value(),
        };
        assert_eq!(ok.decode().unwrap(), body);
        assert!(ok.conversation().is_err());

        let wrong_id = Record {
            id: "t2".into(),
            ..ok.clone()
        };
        assert!(wrong_id.decode().is_err());

        let wrong_kind = Record {
            kind: RecordKind::Conversation,
            ..ok
        };
        assert!(wrong_kind.decode().is_err());
    }

    #[test]
    fn kinds_round_trip() {
        for k in [
            RecordKind::Conversation,
            RecordKind::Turn,
            RecordKind::Schedule,
            RecordKind::Run,
        ] {
            assert_eq!(k.as_str().parse::<RecordKind>().unwrap(), k);
            assert_eq!(
                serde_json::to_value(k).unwrap(),
                serde_json::json!(k.as_str())
            );
        }
    }

    #[test]
    fn ids_are_uuid_v7() {
        let id = new_id();
        let parsed = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 7);
    }

    #[test]
    fn titles() {
        assert_eq!(
            title_from_prompt("  \n  hello   world \nmore", 60),
            "hello world"
        );
        assert_eq!(title_from_prompt("   ", 60), RECORDS.untitled);
        let long = "a".repeat(100);
        for max in [7, 60] {
            let t = title_from_prompt(&long, max);
            assert_eq!(t.chars().count(), max);
            assert!(t.ends_with(&RECORDS.truncation_marker));
        }
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc_ms(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(format_utc_ms(1_796_995_805_042), "2026-12-11T13:30:05.042Z");
        assert_eq!(format_utc_ms(-1), "1969-12-31T23:59:59.999Z");
    }

    /// Record kinds, titles and timestamps recorded at the starting revision
    /// (`config/fixtures/host/compat/records.json`).
    #[test]
    fn records_match_the_recorded_values() {
        let golden: serde_json::Value = serde_json::from_str(include_str!(
            "../../../config/fixtures/host/compat/records.json"
        ))
        .unwrap();
        assert_eq!(max_body_bytes(), golden["max_body_bytes"]);
        let kinds = golden["record_kinds"].as_array().unwrap();
        assert_eq!(kinds.len(), RecordKind::ALL.len());
        for (kind, want) in RecordKind::ALL.into_iter().zip(kinds) {
            assert_eq!(kind.as_str(), want["as_str"]);
            assert_eq!(serde_json::to_value(kind).unwrap(), want["serde"]);
            assert_eq!(kind.as_str().parse::<RecordKind>().unwrap(), kind);
        }
        let titles = &golden["title_from_prompt"];
        let max = titles["max_chars"].as_u64().unwrap() as usize;
        for case in titles["cases"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(title_from_prompt(input, max), case["output"], "{input:?}");
        }
        for case in golden["format_utc_ms"].as_array().unwrap() {
            assert_eq!(format_utc_ms(case["ms"].as_i64().unwrap()), case["output"]);
        }
    }
}
