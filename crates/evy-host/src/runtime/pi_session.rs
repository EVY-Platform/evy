//! Pi session JSONL writer (owner: Task 8): turns canonical history into a Pi v3 session file.
//!
//! Format and reference writer: `$S/pi-spike/driver/pi_session.py`.
//! - One header line `{"type":"session","version":3,"id":<session_id>,"timestamp":..,"cwd":..}`,
//!   then a `model_change` line, then alternating user / assistant `message` entries chained by
//!   `parentId`.
//! - Every assistant message **must** include `usage` (zeros are fine) or Pi crashes on the next
//!   prompt.
//! - Output must be deterministic for a given input (the unit test compares with a golden file), so
//!   derive entry ids from the inputs rather than from randomness.
//! - Timestamps: `record::format_utc_ms`.

#![allow(unused_variables)] // stub: remove when implemented

use std::path::Path;

use anyhow::Result;

use crate::runtime::HistoryTurn;

/// Pi provider name configured in `runtimes/pi/models.json`.
pub const PROVIDER: &str = "ollama";

/// Render the whole session file (newline-terminated JSON lines).
/// `created_at_ms` is the header timestamp.
pub fn render(
    session_id: &str,
    cwd: &str,
    model: &str,
    turns: &[HistoryTurn],
    created_at_ms: i64,
) -> String {
    todo!("Task 8")
}

/// Write `contents` to `path` atomically: write `<path>.tmp` (not `*.jsonl`, so pi-acp never scans
/// it), fsync, rename. Creates the parent directory.
pub fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    todo!("Task 8")
}
