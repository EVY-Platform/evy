//! Apple's Notes app on this Mac: the notes of every account it has, iCloud included. It also writes
//! them, as a note put into Gmail does not reach the app.

use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::call::{FindNote, MoreNote, NewNote, OneNote};
use super::http::Failure;
use super::listed::{Item, Key};
use super::settings::GOOGLE;
use super::{Google, cut};

const SCRIPT: &str = include_str!("../../../../../config/google/notes.js");

impl Google {
    pub(super) async fn notes_app_accounts(&self) -> Result<Value, Failure> {
        self.notes_app(&json!({"action": "accounts"}), false).await
    }

    pub(super) async fn notes_app_find(&self, call: &FindNote) -> Result<Value, Failure> {
        let words: Vec<&str> = (call.query.iter())
            .flat_map(|query| query.split_whitespace())
            .collect();
        let request = json!({
            "action": "find",
            "account": call.notes_account,
            "words": words,
            "max": GOOGLE.limits.notes_found,
        });
        let found = self.notes_app(&request, false).await?;
        for note in found["notes"].as_array().into_iter().flatten() {
            self.list_note(&call.notes_account, note);
        }
        Ok(found)
    }

    pub(super) async fn notes_app_read(&self, call: &OneNote) -> Result<Value, Failure> {
        let request = json!({
            "action": "read",
            "account": call.notes_account,
            "id": call.id,
        });
        let mut note = self.notes_app(&request, false).await?;
        let (text, whole) = cut(note["text"].as_str().unwrap_or_default());
        let text = text.to_owned();
        note["text"] = json!(text);
        note["text_is_whole"] = json!(whole);
        Ok(note)
    }

    pub(super) async fn notes_create(&self, call: &NewNote) -> Result<Value, Failure> {
        let request = json!({
            "action": "create",
            "account": call.notes_account,
            "title": call.title,
            "body": call.body,
        });
        let note = self.notes_app(&request, true).await?;
        self.list_note(&call.notes_account, &note);
        Ok(json!({"created": note}))
    }

    pub(super) async fn notes_append(&self, call: &MoreNote) -> Result<Value, Failure> {
        let request = json!({
            "action": "append",
            "account": call.notes_account,
            "id": call.id,
            "text": call.text,
        });
        let note = self.notes_app(&request, true).await?;
        Ok(json!({"changed": note}))
    }

    fn list_note(&self, account: &str, note: &Value) {
        if let (Some(id), Some(title)) = (note["id"].as_str(), note["title"].as_str()) {
            let title = title.to_owned();
            self.list(
                Key::of(&self.notes_holder(account), id),
                Item::Note { title },
            );
        }
    }

    /// Runs the script on `request`, which `changes` a note or only reads.
    async fn notes_app(&self, request: &Value, changes: bool) -> Result<Value, Failure> {
        let app = &self.settings.notes_app;
        let failed = |why: &str| {
            if changes {
                Failure::unsure(why)
            } else {
                Failure::new(why)
            }
        };
        let mut child = Command::new(&app.program)
            .args(&app.arguments)
            .arg(SCRIPT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Failure::new(format!("EVY could not reach the Notes app: {e}")))?;
        let input = request.to_string();
        let ran = async {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes()).await?;
            }
            child.wait_with_output().await
        };
        let output = match tokio::time::timeout(self.settings.timing.notes_app, ran).await {
            Ok(Ok(output)) => output,
            Ok(Err(_)) => return Err(failed("The connection to the Notes app failed.")),
            Err(_) => {
                return Err(failed(
                    "The Notes app did not answer in time. macOS may be asking the owner whether EVY may use it.",
                ));
            }
        };
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            // -1743 is `errAEEventNotPermitted`.
            if error.contains("-1743") {
                return Err(Failure::new(
                    "macOS does not let EVY use the Notes app. The owner can allow it in System Settings, Privacy & Security, Automation.",
                ));
            }
            return Err(failed("The Notes app reported an error."));
        }
        let answer: Value = serde_json::from_slice(&output.stdout)
            .map_err(|_unreadable| failed("The Notes app gave no answer EVY can read."))?;
        match answer["error"].as_str() {
            None => Ok(answer),
            Some(error) => Err(Failure::new(refused(error))),
        }
    }
}

/// Why the script did nothing.
fn refused(error: &str) -> &'static str {
    match error {
        "no_account" => {
            "The Notes app has not exactly one account of this name. notes_app_accounts lists them."
        }
        "no_note" => "The Notes app has no such note any more. Find it again with notes_app_find.",
        "locked" => "This note is locked with a password, so EVY cannot read or change it.",
        "attachments" => {
            "This note has attachments, which EVY would lose by writing to it, so it left it as it is. Create a new note instead."
        }
        _ => "The Notes app did not do this.",
    }
}
