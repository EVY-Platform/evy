//! What the whole host calls the agent runtimes, their native tool groups and the browsers those
//! drive, with what `config/contracts/runtimes.json` says of each runtime. The adapters behind
//! the names are in [`crate::runtime`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::contracts::{fill, load, placeholders};

crate::contracts::wire_enum! {
    /// The wire name is the stable id: settings values, `runtime_sessions.runtime`, CLI
    /// `--runtime`, install folder prefix.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum RuntimeKind {
        Pi => "pi",
        Hermes => "hermes",
    }
}

impl RuntimeKind {
    pub fn display_name(self) -> &'static str {
        &RUNTIMES.labels[&self]
    }

    #[must_use]
    pub fn other(self) -> RuntimeKind {
        match self {
            RuntimeKind::Pi => RuntimeKind::Hermes,
            RuntimeKind::Hermes => RuntimeKind::Pi,
        }
    }

    /// The runtime whose [`RuntimeKind::as_str`] is exactly `word`.
    pub(crate) fn from_word(word: &str) -> Option<RuntimeKind> {
        (RuntimeKind::ALL.into_iter()).find(|kind| kind.as_str() == word)
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl std::str::FromStr for RuntimeKind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let wanted = s.trim().to_ascii_lowercase();
        match RuntimeKind::from_word(&wanted) {
            Some(kind) => Ok(kind),
            None => bail!(
                "unknown runtime {wanted:?} (expected {})",
                RuntimeKind::ALL.map(RuntimeKind::as_str).join(" or ")
            ),
        }
    }
}

const RUNTIMES_JSON: &str = include_str!("../../../config/contracts/runtimes.json");
pub static RUNTIMES: LazyLock<RuntimesContract> = LazyLock::new(|| {
    load(
        ("config/contracts/runtimes.json", RUNTIMES_JSON),
        RuntimesContract::validate,
    )
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesContract {
    pub labels: BTreeMap<RuntimeKind, String>,
    pub imported_session_prefix: String,
    pub tool_history: ToolHistory,
    mcp_tools: McpToolNames,
    pub streams: BTreeMap<RuntimeKind, StreamFacts>,
}

/// How both runtimes name a tool of an MCP server.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpToolNames {
    /// With `{server}` and `{tool}`, each with every character but ASCII letters and digits
    /// replaced by `separator`.
    name: String,
    separator: String,
}

/// What both runtimes call `tool` of the MCP server `server`. With an empty `tool`: what the names
/// of all its tools start with.
pub(crate) fn mcp_tool_name(server: &str, tool: &str) -> String {
    let names = &RUNTIMES.mcp_tools;
    let clean = |text: &str| text.replace(|c: char| !c.is_ascii_alphanumeric(), &names.separator);
    fill(
        &names.name,
        &[("server", &clean(server)), ("tool", &clean(tool))],
    )
}

/// What a runtime's ACP stream and session open show. The engine reads these, never the
/// runtime's name; an adapter states its own ([`crate::runtime::RuntimeAdapter::stream`]).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamFacts {
    /// The stream event that shows an occurrence of a call ran, one for each allowed call.
    pub ran: Ran,
    /// The end of a call with an empty id never shows: one still open when the turn ends, with
    /// more starts than checks, ran unchecked.
    pub hides_empty_id_ends: bool,
    /// A session open that dies before the hook attached means the hook did not load.
    pub open_dies_without_hook: bool,
    /// The object a browser tool's result text comes in, when it comes in one.
    pub result_envelope: Option<ResultEnvelope>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ran {
    /// Its start: the runtime starts only what its hook let through.
    Start,
    /// Its completion: the runtime reports every call it ran completed.
    Completion,
}

/// `{"<result>": ...}` or `{"<error>": ...}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultEnvelope {
    pub result: String,
    pub error: String,
}

/// How a turn's recorded tool calls read in imported history. The record goes after the owner's
/// request and never into the reply: a model repeats what its earlier replies look like, so a
/// record there comes back as text in place of a tool call.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolHistory {
    /// Appended to the request. `{runtime}` ran the turn; `{calls}` is one line per call.
    pub note: String,
    /// One call: its `{title}` and `{status}`.
    pub call: String,
    /// Follows a call that recorded its `{input}` (JSON).
    pub input: String,
    /// Follows a call that recorded its `{output}` (JSON).
    pub output: String,
    pub separator: String,
    pub untitled: String,
    pub no_status: String,
}

impl RuntimesContract {
    fn validate(&self) -> Result<()> {
        for kind in RuntimeKind::ALL {
            ensure!(self.labels.contains_key(&kind), "no label for {kind:?}");
            ensure!(
                self.streams.contains_key(&kind),
                "no stream facts for {kind:?}"
            );
        }
        placeholders(&self.mcp_tools.name, &["server"])?;
        ensure!(
            self.mcp_tools.name.ends_with("{tool}"),
            "an MCP tool's name must end with {{tool}}"
        );
        let history = &self.tool_history;
        placeholders(&history.note, &["runtime", "calls"])?;
        placeholders(&history.call, &["title", "status"])?;
        placeholders(&history.input, &["input"])?;
        placeholders(&history.output, &["output"])?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolGroup {
    /// Read, write, edit and search files, in the workspace or outside it.
    Files,
    Shell,
    /// Drive the owner's own browser.
    Browser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    Chrome,
    Edge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserTarget {
    /// The owner's own, signed in as them.
    Owners,
    Profile(BrowserChoice),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserChoice {
    pub browser: Browser,
    /// The profile's user data folder: the owner's own, or a test's throwaway one.
    pub user_data_dir: PathBuf,
}
