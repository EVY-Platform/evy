//! The host's classifier and decision logic on stdio, for the training scripts
//! (`training/permissions/host_ref.py` starts it once per run from `EVY_PERMISSION_REF`).
//!
//! One JSON request per line in, one reply per line out, in order: `{"ok": <answer>}` or
//! `{"error": "<why>"}`. The requests are those of `evy_host::engine::permission_reference`.
//! It ends when stdin closes.

use std::io::{BufRead as _, Write as _};

use anyhow::Result;
use evy_host::engine::permission_reference;
use serde_json::{Value, json};

fn main() -> Result<()> {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = serde_json::from_str::<Value>(&line)
            .map_err(anyhow::Error::from)
            .and_then(|request| permission_reference::answer(&request));
        let reply = match answer {
            Ok(answer) => json!({ "ok": answer }),
            Err(e) => json!({ "error": format!("{e:#}") }),
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}
