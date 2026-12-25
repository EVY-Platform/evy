//! One command with an administrator's rights, through the system's own password prompt. The
//! password stays in that prompt: EVY never sees it.

use std::ffi::OsString;
use std::path::Path;
use std::process::Output;
use std::sync::LazyLock;
use std::{fmt, io};

use anyhow::Result;
use evy_contracts::os::{Os, PerOs};
use evy_contracts::{embedded, fill};
use serde::Deserialize;

use super::command;
use crate::config::InstallSettings;
use crate::text::shell_word;

const ELEVATE_JSON: &str = include_str!("../../../../config/install/elevate.json");

static ELEVATE: LazyLock<Resource> =
    LazyLock::new(|| embedded("config/install/elevate.json", ELEVATE_JSON));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    programs: PerOs<Prompt>,
    messages: Messages,
}

/// The program that shows the prompt and then runs the words after it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompt {
    /// `{root}` is the folder that stands for this computer, empty for the computer itself.
    command: Vec<String>,
    /// How it ends when I close the prompt.
    closed: Ending,
    /// How it ends when it has nowhere to show the prompt.
    unavailable: Ending,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ending {
    code: i32,
    /// Text it prints then, when the code alone also means something else.
    says: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Messages {
    closed: String,
    unavailable: String,
}

impl Ending {
    fn is(&self, ended: &Output) -> bool {
        ended.status.code() == Some(self.code)
            && (self.says.as_ref()).is_none_or(|says| command::said(ended).contains(says))
    }
}

/// Why a command that needs an administrator never ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// I closed the password prompt.
    Closed,
    /// Nothing here can ask for a password, so I have to run `command` myself.
    Unavailable { command: String },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let messages = &ELEVATE.messages;
        match self {
            Refused::Closed => f.write_str(&messages.closed),
            Refused::Unavailable { command } => {
                f.write_str(&fill(&messages.unavailable, &[("command", command)]))
            }
        }
    }
}

impl std::error::Error for Refused {}

/// Runs `argv` as an administrator. The error holds a [`Refused`] when it never ran.
pub(super) async fn run(
    os: Os,
    root: &str,
    settings: &InstallSettings,
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
) -> Result<()> {
    let prompt = ELEVATE.programs.get(os);
    let unavailable = || Refused::Unavailable {
        command: shell_line(argv),
    };
    let asking: Vec<String> = (prompt.command.iter())
        .map(|word| fill(word, &[("root", root)]))
        .chain(argv.iter().cloned())
        .collect();
    let ended = match command::output(settings, &asking, cwd, env, settings.step_timeout).await {
        Ok(ended) => ended,
        // The program that would ask is not installed.
        Err(error) if is_missing(&error) => return Err(error.context(unavailable())),
        Err(error) => return Err(error),
    };
    if prompt.closed.is(&ended) {
        return Err(Refused::Closed.into());
    }
    let ran = command::succeeded(settings, &asking, &ended);
    if prompt.unavailable.is(&ended) {
        return ran.map_err(|error| error.context(unavailable()));
    }
    ran
}

fn is_missing(error: &anyhow::Error) -> bool {
    (error.downcast_ref::<io::Error>()).is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// `argv` as I can paste it into a shell.
fn shell_line(argv: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-:=".contains(c);
    let words: Vec<String> = (argv.iter())
        .map(|word| {
            if !word.is_empty() && word.chars().all(plain) {
                word.clone()
            } else {
                shell_word(word)
            }
        })
        .collect();
    words.join(" ")
}
