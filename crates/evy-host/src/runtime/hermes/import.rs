//! One history import: the chat written to a staging file, and Hermes' own Python run over it once.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use evy_contracts::{HERMES_SESSION, SESSIONS};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;

use crate::disk::remove_if_present;
use crate::runtime::HistoryTurn;
use crate::runtime::files::write_atomic;
use crate::runtime::process::LaunchSpec;

const IMPORT_SCRIPT: &str = include_str!("../../../../../runtimes/hermes/import_session.py");

/// The staging file, a full copy of the chat. [`Staged::remove`] ends it; a drop, when the import
/// is cancelled, removes it too. Empty once `remove` ran.
pub(super) struct Staged(Option<PathBuf>);

impl Staged {
    /// Removes the file. An error leaves the copy on disk, so the owner must hear of it.
    pub(super) fn remove(mut self) -> Result<()> {
        self.0.take().map_or(Ok(()), |file| {
            remove_if_present(&file).context("a copy of the chat is left on disk")
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let Some(file) = self.0.take() else {
            return;
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a cancelled import has nobody to tell"
        )]
        let _ = std::fs::remove_file(file);
    }
}

/// Writes the import's input to `file`.
pub(super) fn stage(
    file: &Path,
    session_id: &str,
    cwd: &str,
    turns: &[HistoryTurn],
) -> Result<Staged> {
    let spec = import_spec(session_id, cwd, turns);
    let bytes = serde_json::to_vec(&spec).context("encoding the Hermes import")?;
    write_atomic(file, &bytes)?;
    Ok(Staged(Some(file.to_path_buf())))
}

/// Runs `launch` with the import script on its stdin and waits for it, up to `timeout`.
pub(super) async fn run(launch: &LaunchSpec, session_id: &str, timeout: Duration) -> Result<()> {
    let mut child = launch
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", launch.describe()))?;
    let mut stdin = child
        .stdin
        .take()
        .context("the import's stdin is missing")?;
    let run = async {
        let written = stdin.write_all(IMPORT_SCRIPT.as_bytes()).await;
        drop(stdin);
        let output = child.wait_with_output().await?;
        std::io::Result::Ok((written, output))
    };
    let (written, output) = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_elapsed| {
            anyhow!("the Hermes import of session {session_id} took longer than {timeout:?}")
        })?
        .with_context(|| format!("running the Hermes import of session {session_id}"))?;
    imported(session_id, written, &output)
}

/// Whether the import ran. A failed exit is the error, with what the child said: it also explains
/// a script that could not be `written`. A child that ended well without the whole script did not
/// run it.
pub(super) fn imported(
    session_id: &str,
    written: std::io::Result<()>,
    output: &Output,
) -> Result<()> {
    let said = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "Hermes import of session {session_id} failed ({}): {}",
        output.status,
        said.trim()
    );
    written.with_context(|| {
        format!(
            "handing the import script of session {session_id} to Hermes' Python, which said: {}",
            said.trim()
        )
    })
}

pub(super) fn file_name(session_id: &str) -> String {
    format!("{session_id}.{}", HERMES_SESSION.layout.import_extension)
}

/// The import script's input: one user and one assistant message per turn, in order, and the
/// gateway call that imports them (`import` in `config/contracts/hermes-session.json`). `cwd` is
/// the workspace the session belongs to.
pub(super) fn import_spec(session_id: &str, cwd: &str, turns: &[HistoryTurn]) -> Value {
    let roles = &SESSIONS.roles;
    let messages: Vec<Value> = turns
        .iter()
        .flat_map(|t| {
            let ts = t.completed_at_ms as f64 / 1000.0;
            [
                (&roles.user, &t.user_text),
                (&roles.assistant, &t.assistant_text),
            ]
            .map(|(role, content)| {
                json!({
                    "role": role,
                    "content": content,
                    "message_uid": message_uid(&t.turn_id, role),
                    "timestamp": ts,
                })
            })
        })
        .collect();
    json!({
        "session_id": session_id,
        "cwd": cwd,
        "source": HERMES_SESSION.source,
        "turns": messages,
        "import": HERMES_SESSION.import,
    })
}

/// A Hermes-shaped message uid derived from the canonical turn id and the role, so the same turn
/// always imports with the same uids (`message_uid` in `config/contracts/hermes-session.json`).
pub(super) fn message_uid(turn_id: &str, role: &str) -> String {
    HERMES_SESSION
        .message_uid
        .derive(&[("turn_id", turn_id), ("role", role)])
}
