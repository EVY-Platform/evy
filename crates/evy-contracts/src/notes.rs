//! The tools of the Notes app of a Mac (`config/contracts/notes.json`). Each runtime runs them itself:
//! Pi's extension (`runtimes/pi/evy-notes.ts`) and Hermes' plugin (`runtimes/hermes/evy/notes.py`)
//! read a copy of this file, which the host writes beside them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use serde::Deserialize;

use crate::load;
use crate::os::Os;

pub const NOTES_JSON: &str = include_str!("../../../config/contracts/notes.json");
pub static NOTES: LazyLock<NotesContract> = LazyLock::new(|| {
    load(
        ("config/contracts/notes.json", NOTES_JSON),
        NotesContract::validate,
    )
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotesContract {
    /// The only system that has the app.
    pub os: Os,
    /// What runs the script (`runtimes/notes/notes.js`), whose path comes after `arguments`. The
    /// request is on its standard input.
    pub program: String,
    pub arguments: Vec<String>,
    /// What the program's error says when macOS does not let EVY control the app
    /// (`errAEEventNotPermitted`).
    pub not_allowed: String,
    /// The toolset Hermes' plugin puts the tools in, which its profile has to name.
    pub hermes_toolset: String,
    pub limits: NotesLimits,
    /// By the name both runtimes show the model.
    pub tools: BTreeMap<String, NotesTool>,
    /// What the model is told, by the script's word for it or by how the script ended.
    pub errors: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotesLimits {
    /// Seconds for one call. My answer to macOS, the first time, has to fit in it too.
    pub wait_s: u64,
    pub found: usize,
    /// How much of a note is read.
    pub text_characters: usize,
    /// The longest answer the script may give.
    pub result_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotesTool {
    pub description: String,
    /// A call that did not say how it ended may have written a note.
    pub changes: bool,
    pub input_schema: serde_json::Value,
}

impl NotesContract {
    fn validate(&self) -> Result<()> {
        let limits = &self.limits;
        // A character is at most six bytes of JSON.
        ensure!(
            limits.wait_s > 0
                && limits.found > 0
                && limits.result_bytes > 6 * limits.text_characters,
            "the longest note that is read has to fit in the longest answer"
        );
        ensure!(!self.tools.is_empty(), "no tools");
        for (name, tool) in &self.tools {
            let schema = &tool.input_schema;
            ensure!(
                schema["type"] == "object" && schema["additionalProperties"] == false,
                "{name} has to refuse arguments it does not know"
            );
        }
        let words = [
            "arguments",
            "attachments",
            "failed",
            "late",
            "locked",
            "no_note",
            "not_allowed",
            "shared",
            "unsure",
        ];
        ensure!(
            (self.errors.keys().map(String::as_str)).eq(BTreeSet::from(words)),
            "the errors must be exactly {words:?}"
        );
        Ok(())
    }
}
