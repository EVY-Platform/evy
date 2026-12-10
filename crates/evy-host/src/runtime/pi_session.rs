//! Pi session JSONL writer: turns canonical history into a Pi v3 session file.
//!
//! Format (verified against Pi 1.8.0 + pi-acp `69377cb5`, reference writer
//! `$S/pi-spike/driver/pi_session.py`):
//!
//! - One header line `{"type":"session","version":3,"id":<session_id>,"timestamp":..,"cwd":..}`.
//!   `cwd` must exist inside the container (`/workspace`). pi-acp finds the file by the `id` in this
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
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::record::format_utc_ms;
use crate::runtime::HistoryTurn;

/// Pi provider name configured in `runtimes/pi/models.json`.
pub const PROVIDER: &str = "ollama";
/// The `api` of that provider (`models.json`), recorded on every assistant message.
pub const API: &str = "openai-completions";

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
    provider: &'static str,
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
    api: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'static str>,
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
            let digest = Sha256::digest(format!("{}/{n}", self.session_id).as_bytes());
            let id = hex::encode(&digest[..4]);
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
    model: &str,
    turns: &[HistoryTurn],
    created_at_ms: i64,
) -> String {
    let mut ids = EntryIds {
        session_id,
        next: 0,
        used: HashSet::new(),
    };
    let mut out = String::new();
    push(
        &mut out,
        &Header {
            kind: "session",
            version: 3,
            id: session_id,
            timestamp: format_utc_ms(created_at_ms),
            cwd,
        },
    );
    let root = ids.next();
    push(
        &mut out,
        &ModelChange {
            kind: "model_change",
            id: root.clone(),
            parent_id: None,
            timestamp: format_utc_ms(created_at_ms),
            provider: PROVIDER,
            model_id: model,
        },
    );

    let mut parent = root;
    for turn in turns {
        let user_ms = turn.completed_at_ms - 1;
        let user_id = ids.next();
        push(
            &mut out,
            &MessageEntry {
                kind: "message",
                id: user_id.clone(),
                parent_id: parent,
                timestamp: format_utc_ms(user_ms),
                message: Message {
                    role: "user",
                    content: [TextBlock {
                        kind: "text",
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
                kind: "message",
                id: assistant_id.clone(),
                parent_id: user_id,
                timestamp: format_utc_ms(assistant_ms),
                message: Message {
                    role: "assistant",
                    content: [TextBlock {
                        kind: "text",
                        text: &turn.assistant_text,
                    }],
                    api: Some(API),
                    provider: Some(PROVIDER),
                    model: Some(model),
                    usage: Some(Usage::default()),
                    stop_reason: Some("stop"),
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

/// Write `contents` to `path` atomically: write `<path>.tmp` (not `*.jsonl`, so pi-acp never scans
/// it), fsync, rename. Creates the parent directory.
pub fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp_name);
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    // Make the rename durable too (best effort).
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn turns() -> Vec<HistoryTurn> {
        vec![
            HistoryTurn {
                turn_id: "t1".into(),
                user_text: "Hi, I'm planning a trip to the islands next week.".into(),
                assistant_text: "Sounds lovely! How can I help with the trip?".into(),
                completed_at_ms: 1_796_995_805_042,
            },
            HistoryTurn {
                turn_id: "t2".into(),
                user_text: "Remember this: my ferry booking code is ZX-4471.".into(),
                assistant_text: "Got it. Your ferry booking code is \"ZX-4471\".\nSafe travels!"
                    .into(),
                completed_at_ms: 1_796_995_865_000,
            },
        ]
    }

    /// The shape Pi 1.8.0 accepted in the spike (`pi_session.py`), as compact JSON. Entry ids are
    /// the first 4 bytes of sha256("<session id>/<n>"), hex.
    const GOLDEN: &str = concat!(
        r#"{"type":"session","version":3,"id":"evy-0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b","timestamp":"2026-12-11T13:30:00.000Z","cwd":"/workspace"}"#,
        "\n",
        r#"{"type":"model_change","id":"8cb76bf4","parentId":null,"timestamp":"2026-12-11T13:30:00.000Z","provider":"ollama","modelId":"qwen3.5:2b-mlx"}"#,
        "\n",
        r#"{"type":"message","id":"13e20576","parentId":"8cb76bf4","timestamp":"2026-12-11T13:30:05.041Z","message":{"role":"user","content":[{"type":"text","text":"Hi, I'm planning a trip to the islands next week."}],"timestamp":1796995805041}}"#,
        "\n",
        r#"{"type":"message","id":"ef76685c","parentId":"13e20576","timestamp":"2026-12-11T13:30:05.042Z","message":{"role":"assistant","content":[{"type":"text","text":"Sounds lovely! How can I help with the trip?"}],"api":"openai-completions","provider":"ollama","model":"qwen3.5:2b-mlx","usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"stop","timestamp":1796995805042}}"#,
        "\n",
        r#"{"type":"message","id":"3b5f0b34","parentId":"ef76685c","timestamp":"2026-12-11T13:31:04.999Z","message":{"role":"user","content":[{"type":"text","text":"Remember this: my ferry booking code is ZX-4471."}],"timestamp":1796995864999}}"#,
        "\n",
        r#"{"type":"message","id":"b8f54f73","parentId":"3b5f0b34","timestamp":"2026-12-11T13:31:05.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Got it. Your ferry booking code is \"ZX-4471\".\nSafe travels!"}],"api":"openai-completions","provider":"ollama","model":"qwen3.5:2b-mlx","usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"stop","timestamp":1796995865000}}"#,
        "\n",
    );

    const SID: &str = "evy-0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

    #[test]
    fn matches_golden() {
        let out = render(
            SID,
            "/workspace",
            "qwen3.5:2b-mlx",
            &turns(),
            1_796_995_800_000,
        );
        assert_eq!(out, GOLDEN);
        // Deterministic.
        assert_eq!(
            out,
            render(
                SID,
                "/workspace",
                "qwen3.5:2b-mlx",
                &turns(),
                1_796_995_800_000
            )
        );
    }

    #[test]
    fn ids_depend_on_the_session() {
        let out = render(SID, "/workspace", "m", &[], 0);
        let mc: Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        let id = mc["id"].as_str().unwrap();
        assert_eq!(id.len(), 8);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        // Another session gets other ids.
        let other = render("evy-other", "/workspace", "m", &[], 0);
        let mc2: Value = serde_json::from_str(other.lines().nth(1).unwrap()).unwrap();
        assert_ne!(mc2["id"], mc["id"]);
    }

    #[test]
    fn chain_and_usage() {
        let many: Vec<HistoryTurn> = (0..300)
            .map(|i| HistoryTurn {
                turn_id: format!("t{i}"),
                user_text: format!("q{i}"),
                assistant_text: format!("a{i}"),
                completed_at_ms: 1_000_000 + i * 1000,
            })
            .collect();
        let out = render("evy-x", "/workspace", "m", &many, 5);
        let lines: Vec<Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2 + 2 * many.len());
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["id"], "evy-x");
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
                    assert_eq!(line["message"]["model"], "m");
                }
            }
        }
    }

    #[test]
    fn empty_history_is_header_and_model_change() {
        let out = render("evy-e", "/workspace", "m", &[], 0);
        assert_eq!(out.lines().count(), 2);
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn write_atomic_creates_parent_and_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent/sessions/evy/evy-1.jsonl");
        write_atomic(&path, "a\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\n");
        write_atomic(&path, "b\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "b\n");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("evy-1.jsonl")]);
    }
}
