//! Canonical history records: the append-only log that the store keeps and sync exchanges.
//!
//! - IDs are UUID v7 strings.
//! - Each conversation or turn record uses its entity ID. Each schedule revision and run
//!   transition has its own event ID, so independent hosts can append to the same occurrence.
//! - `origin` is the host ID of the host that created the record; `seq` is per origin, contiguous
//!   from 1.
//! - Turn order within a conversation: `completed_at_ms`, then `id`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::RECORDS;
use crate::runtime_names::RuntimeKind;
use crate::schedule::{Occurrence, RunEvent, Schedule};

/// A record body above this size (serialized JSON bytes) is rejected.
pub fn max_body_bytes() -> usize {
    RECORDS.max_body_bytes
}

/// The start of a host's or a record's ID, for a line people read.
pub fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub origin: String,
    pub seq: u64,
    pub kind: RecordKind,
    pub body: Value,
}

crate::wire_enum! {
    /// The wire name is the value stored in `records.kind`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum RecordKind {
        Conversation => "conversation",
        Turn => "turn",
        Schedule => "schedule",
        Run => "run",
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
    /// What I added while the turn ran, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steering: Vec<SteeringMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<Occurrence>,
    pub started_at_ms: i64,
    pub completed_at_ms: i64,
}

/// A message of mine that a running turn took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringMessage {
    pub text: String,
    /// Where the reply stood when the turn took it: this many bytes of `assistant_text` and this
    /// many calls of `tool_activity` come before the message.
    pub reply_bytes: usize,
    pub tool_calls: usize,
}

/// All I asked for in one turn: the message that started it, then what I added while it ran.
pub fn said(user_text: &str, steering: &[SteeringMessage]) -> String {
    let mut all = vec![user_text];
    all.extend(steering.iter().map(|message| message.text.as_str()));
    all.join("\n\n")
}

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

    pub fn to_value(&self) -> Value {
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
        return RECORDS.untitled.to_owned();
    }
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut cut: String = collapsed.chars().take(max - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push(RECORDS.truncation_marker);
    cut
}

/// A tool call of a turn as the runtime reported it, saved and synced with the turn. The chat
/// shows a view of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivity {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `config/fixtures/host/record.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        turn: TurnFixture,
        record: RecordFixture,
        /// Read by the host, which makes the ids.
        #[serde(rename = "uuid_version")]
        _uuid_version: serde::de::IgnoredAny,
        titles: Titles,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TurnFixture {
        id: String,
        other_id: String,
        conversation_id: String,
        model: String,
        user_text: String,
        assistant_text: String,
        started_at_ms: i64,
        completed_at_ms: i64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RecordFixture {
        origin: String,
        seq: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Titles {
        max_chars: usize,
        messy: TitleCase,
        blank: Vec<String>,
        /// Cut right after a space.
        cut: CutTitle,
        long: LongTitle,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TitleCase {
        input: String,
        output: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CutTitle {
        input: String,
        max_chars: usize,
        kept: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LongTitle {
        char: String,
        length: usize,
        max_chars: Vec<usize>,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/record.json")).unwrap()
    });

    fn turn(id: &str) -> TurnBody {
        let t = &FX.turn;
        TurnBody {
            id: id.into(),
            conversation_id: t.conversation_id.clone(),
            parent_turn_id: None,
            runtime: RuntimeKind::Pi,
            model: t.model.clone(),
            user_text: t.user_text.clone(),
            assistant_text: t.assistant_text.clone(),
            tool_activity: Vec::new(),
            steering: Vec::new(),
            scheduled: None,
            started_at_ms: t.started_at_ms,
            completed_at_ms: t.completed_at_ms,
        }
    }

    #[test]
    fn decode_checks_kind_and_id() {
        let body = RecordBody::Turn(turn(&FX.turn.id));
        let ok = Record {
            id: FX.turn.id.clone(),
            origin: FX.record.origin.clone(),
            seq: FX.record.seq,
            kind: RecordKind::Turn,
            body: body.to_value(),
        };
        assert_eq!(ok.decode().unwrap(), body);
        assert!(ok.conversation().is_err());

        let wrong_id = Record {
            id: FX.turn.other_id.clone(),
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
    fn titles() {
        let titles = &FX.titles;
        assert_eq!(
            title_from_prompt(&titles.messy.input, titles.max_chars),
            titles.messy.output
        );
        for blank in &titles.blank {
            let title = title_from_prompt(blank, titles.max_chars);
            assert_eq!(title, RECORDS.untitled, "{blank:?}");
        }
        let cut = &titles.cut;
        assert_eq!(
            title_from_prompt(&cut.input, cut.max_chars),
            format!("{}{}", cut.kept, RECORDS.truncation_marker)
        );
        let long = titles.long.char.repeat(titles.long.length);
        for &max in &titles.long.max_chars {
            let t = title_from_prompt(&long, max);
            assert_eq!(t.chars().count(), max);
            assert!(t.ends_with(RECORDS.truncation_marker));
            let at_limit = titles.long.char.repeat(max);
            assert_eq!(title_from_prompt(&at_limit, max), at_limit);
        }
    }
}
