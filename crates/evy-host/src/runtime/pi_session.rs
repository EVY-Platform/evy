//! Pi session JSONL writer: turns canonical history into a Pi v3 session file.
//!
//! Format (verified against Pi 1.8.0 + pi-acp `69377cb5`, reference writer
//! `$S/pi-spike/driver/pi_session.py`):
//!
//! - One header line `{"type":"session","version":3,"id":<session_id>,"timestamp":..,"cwd":..}`.
//!   `cwd` must exist (the runtime's workspace). pi-acp finds the file by the `id` in this
//!   header, wherever it sits under `agent/sessions/`.
//! - A `model_change` line (`provider`, `modelId`), the root of the entry chain.
//! - Alternating user / assistant `message` entries chained by `parentId`.
//! - Every assistant message **must** include `api`, `provider`, `model` and `usage` (zeros are
//!   fine): without `usage` Pi crashes on the next prompt ("Cannot read properties of undefined
//!   (reading 'totalTokens')").
//!
//! Output is deterministic for a given input: entry ids are derived from the session id and the
//! entry's position, and every timestamp comes from the inputs.

use std::collections::HashSet;

use serde::Serialize;

use crate::contracts::{PI_SESSION, SESSIONS};

use crate::record::format_utc_ms;
use crate::runtime::HistoryTurn;

/// The model a session file records: Pi's provider key and `api` (from
/// `config/runtimes/pi/models.json`) and the model id from the settings.
#[derive(Clone, Copy, Debug)]
pub struct SessionModel<'a> {
    pub provider: &'a str,
    pub api: &'a str,
    pub model: &'a str,
}

#[derive(Serialize)]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    version: u32,
    id: &'a str,
    timestamp: String,
    cwd: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelChange<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
    parent_id: Option<String>,
    timestamp: String,
    provider: &'a str,
    model_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessageEntry<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: String,
    parent_id: String,
    timestamp: String,
    message: Message<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Message<'a> {
    role: &'static str,
    content: [TextBlock<'a>; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    api: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_reason: Option<&'static str>,
    timestamp: i64,
}

#[derive(Serialize)]
struct TextBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Usage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total_tokens: u64,
    cost: Cost,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Cost {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
}

/// Deterministic, unique 8-hex-char entry ids (Pi's own ids have the same shape).
struct EntryIds<'a> {
    session_id: &'a str,
    next: u64,
    used: HashSet<String>,
}

impl EntryIds<'_> {
    fn next(&mut self) -> String {
        loop {
            let n = self.next;
            self.next += 1;
            let id = PI_SESSION.entry_id(self.session_id, n);
            if self.used.insert(id.clone()) {
                return id;
            }
        }
    }
}

/// Render the whole session file (newline-terminated JSON lines).
/// `created_at_ms` is the header (and `model_change`) timestamp. Each turn's user message is
/// stamped `completed_at_ms - 1` and its assistant message `completed_at_ms`.
pub fn render(
    session_id: &str,
    cwd: &str,
    model: SessionModel<'_>,
    turns: &[HistoryTurn],
    created_at_ms: i64,
) -> String {
    let mut ids = EntryIds {
        session_id,
        next: PI_SESSION.entry_id.first,
        used: HashSet::new(),
    };
    let mut out = String::new();
    push(
        &mut out,
        &Header {
            kind: &PI_SESSION.entry_types.header,
            version: PI_SESSION.version,
            id: session_id,
            timestamp: format_utc_ms(created_at_ms),
            cwd,
        },
    );
    let root = ids.next();
    push(
        &mut out,
        &ModelChange {
            kind: &PI_SESSION.entry_types.model_change,
            id: root.clone(),
            parent_id: None,
            timestamp: format_utc_ms(created_at_ms),
            provider: model.provider,
            model_id: model.model,
        },
    );

    let mut parent = root;
    for turn in turns {
        let user_ms = turn.completed_at_ms + PI_SESSION.user_offset_ms;
        let user_id = ids.next();
        push(
            &mut out,
            &MessageEntry {
                kind: &PI_SESSION.entry_types.message,
                id: user_id.clone(),
                parent_id: parent,
                timestamp: format_utc_ms(user_ms),
                message: Message {
                    role: &SESSIONS.roles.user,
                    content: [TextBlock {
                        kind: &PI_SESSION.content_type,
                        text: &turn.user_text,
                    }],
                    api: None,
                    provider: None,
                    model: None,
                    usage: None,
                    stop_reason: None,
                    timestamp: user_ms,
                },
            },
        );
        let assistant_ms = turn.completed_at_ms;
        let assistant_id = ids.next();
        push(
            &mut out,
            &MessageEntry {
                kind: &PI_SESSION.entry_types.message,
                id: assistant_id.clone(),
                parent_id: user_id,
                timestamp: format_utc_ms(assistant_ms),
                message: Message {
                    role: &SESSIONS.roles.assistant,
                    content: [TextBlock {
                        kind: &PI_SESSION.content_type,
                        text: &turn.assistant_text,
                    }],
                    api: Some(model.api),
                    provider: Some(model.provider),
                    model: Some(model.model),
                    usage: Some(Usage::default()),
                    stop_reason: Some(&PI_SESSION.stop_reason),
                    timestamp: assistant_ms,
                },
            },
        );
        parent = assistant_id;
    }
    out
}

fn push(out: &mut String, entry: &impl Serialize) {
    out.push_str(&serde_json::to_string(entry).expect("session entries always serialize"));
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;
    use serde_json::Value;

    /// `config/fixtures/host/pi_session.json`.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        session_id: String,
        cwd: String,
        model: ModelFixture,
        created_at_ms: i64,
        turns: Vec<HistoryTurn>,
        synthetic: Synthetic,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ModelFixture {
        provider: String,
        api: String,
        id: String,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Synthetic {
        model: String,
        other_session_id: String,
        chain_session_id: String,
        empty_session_id: String,
        entry_id_hex_chars: usize,
        chain: Chain,
    }

    /// A long history; `{i}` is the turn's index.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Chain {
        turns: i64,
        first_completed_at_ms: i64,
        step_ms: i64,
        created_at_ms: i64,
        turn_id: String,
        user_text: String,
        assistant_text: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/pi_session.json"
        ))
        .unwrap()
    });

    /// The shape Pi 1.8.0 accepted in the spike (`pi_session.py`), as compact JSON. Entry ids are
    /// the first 4 bytes of sha256("<session id>/<n>"), hex.
    const GOLDEN: &str = include_str!("../../../../config/fixtures/host/pi-session.jsonl");

    fn model(id: &str) -> SessionModel<'_> {
        SessionModel {
            provider: &FX.model.provider,
            api: &FX.model.api,
            model: id,
        }
    }

    fn render_golden() -> String {
        render(
            &FX.session_id,
            &FX.cwd,
            model(&FX.model.id),
            &FX.turns,
            FX.created_at_ms,
        )
    }

    #[test]
    fn matches_golden() {
        let out = render_golden();
        assert_eq!(out, GOLDEN);
        // Deterministic.
        assert_eq!(out, render_golden());
    }

    /// A turn that used tools reaches Pi as two text messages: the tool record is in the
    /// request and the assistant message is the reply alone.
    #[test]
    fn tool_calls_stay_out_of_the_assistant_message() {
        let f = crate::runtime::tests::tool_history();
        let model = SessionModel {
            provider: &f.model.provider,
            api: &f.model.api,
            model: &f.model.id,
        };
        let turns = [HistoryTurn::from(f.turn.clone())];
        let out = render(&f.session_id, &f.cwd, model, &turns, 0);
        let messages: Vec<Value> = (out.lines())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["type"] == PI_SESSION.entry_types.message.as_str())
            .map(|entry| entry["message"].clone())
            .collect();
        let sent: Vec<(&str, &str)> = (messages.iter())
            .map(|m| {
                let content = m["content"].as_array().unwrap();
                assert_eq!(content.len(), 1);
                (
                    m["role"].as_str().unwrap(),
                    content[0]["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            sent,
            [
                (SESSIONS.roles.user.as_str(), f.user_text.as_str()),
                (
                    SESSIONS.roles.assistant.as_str(),
                    f.turn.assistant_text.as_str()
                ),
            ]
        );
    }

    #[test]
    fn ids_depend_on_the_session() {
        let syn = &FX.synthetic;
        let out = render(&FX.session_id, &FX.cwd, model(&syn.model), &[], 0);
        let mc: Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        let id = mc["id"].as_str().unwrap();
        assert_eq!(id.len(), syn.entry_id_hex_chars);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        // Another session gets other ids.
        let other = render(&syn.other_session_id, &FX.cwd, model(&syn.model), &[], 0);
        let mc2: Value = serde_json::from_str(other.lines().nth(1).unwrap()).unwrap();
        assert_ne!(mc2["id"], mc["id"]);
    }

    #[test]
    fn chain_and_usage() {
        let syn = &FX.synthetic;
        let c = &syn.chain;
        let many: Vec<HistoryTurn> = (0..c.turns)
            .map(|i| {
                let n = i.to_string();
                let at = [("i", n.as_str())];
                HistoryTurn {
                    turn_id: crate::contracts::fill(&c.turn_id, &at),
                    user_text: crate::contracts::fill(&c.user_text, &at),
                    assistant_text: crate::contracts::fill(&c.assistant_text, &at),
                    completed_at_ms: c.first_completed_at_ms + i * c.step_ms,
                }
            })
            .collect();
        let out = render(
            &syn.chain_session_id,
            &FX.cwd,
            model(&syn.model),
            &many,
            c.created_at_ms,
        );
        let lines: Vec<Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2 + 2 * many.len());
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["id"], syn.chain_session_id.as_str());
        assert_eq!(lines[1]["type"], "model_change");
        let mut seen = HashSet::new();
        for pair in lines.windows(2).skip(1) {
            assert_eq!(pair[1]["parentId"], pair[0]["id"]);
        }
        for (i, line) in lines.iter().enumerate().skip(1) {
            assert!(seen.insert(line["id"].as_str().unwrap().to_string()));
            if i >= 2 {
                let role = &line["message"]["role"];
                if i % 2 == 0 {
                    assert_eq!(role, "user");
                } else {
                    assert_eq!(role, "assistant");
                    assert_eq!(line["message"]["usage"]["totalTokens"], 0);
                    assert_eq!(line["message"]["model"], syn.model.as_str());
                }
            }
        }
    }

    #[test]
    fn empty_history_is_header_and_model_change() {
        let syn = &FX.synthetic;
        let out = render(&syn.empty_session_id, &FX.cwd, model(&syn.model), &[], 0);
        assert_eq!(out.lines().count(), 2);
        assert!(out.ends_with('\n'));
    }

    /// The session file EVY wrote at the starting revision, byte for byte, so imports stay
    /// loadable by the pinned Pi (`config/fixtures/host/compat/pi_session.json`).
    #[test]
    fn session_file_matches_the_recorded_bytes() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/compat/pi_session.json"
        ))
        .unwrap();
        let inputs = &golden["inputs"];
        let turns: Vec<HistoryTurn> = serde_json::from_value(inputs["turns"].clone()).unwrap();
        let constants = &golden["constants"];
        let session_id = inputs["session_id"].as_str().unwrap();
        let text = render(
            session_id,
            inputs["cwd"].as_str().unwrap(),
            SessionModel {
                provider: constants["provider"].as_str().unwrap(),
                api: constants["api"].as_str().unwrap(),
                model: inputs["model"].as_str().unwrap(),
            },
            &turns,
            inputs["created_at_ms"].as_i64().unwrap(),
        );
        assert_eq!(text, golden["jsonl"]);
        assert_eq!(PI_SESSION.version, constants["header_version"]);
        let first = PI_SESSION.entry_id.first;
        let ids: Vec<String> = (first..first + 5)
            .map(|n| PI_SESSION.entry_id(session_id, n))
            .collect();
        assert_eq!(serde_json::json!(ids), golden["entry_ids_first_five"]);
    }
}
