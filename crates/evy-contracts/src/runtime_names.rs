//! What the whole host calls the agent runtimes, their native tool groups and the browsers those
//! drive, with what `config/contracts/runtimes.json` says of each runtime. The adapters behind
//! the names are in `evy_host::runtime`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{fill, load, placeholders};

crate::wire_enum! {
    /// The wire name is the stable id: settings values, `runtime_sessions.runtime`, CLI
    /// `--runtime`, install folder prefix.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum RuntimeKind {
        Pi => "pi",
        Hermes => "hermes",
    }
}

crate::wire_enum! {
    /// Something one runtime can do and another may not. How a runtime does what every one can is
    /// in [`StreamFacts`].
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum Feature {
        /// A message joins the turn that runs (`_session/steering`).
        Steering => "steering",
        /// `session/close`.
        SessionClose => "session_close",
        /// `session/load`, which reopens a chat after a restart or an import. Every runtime has it.
        SessionLoad => "session_load",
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

    /// Whether EVY uses `feature` of this runtime. The contract decides, not what the installed
    /// agent advertises.
    pub fn supports(self, feature: Feature) -> bool {
        RUNTIMES.features[&self][&feature]
    }

    /// The features EVY uses of this runtime, in the order of [`Feature::ALL`].
    pub fn features(self) -> Vec<Feature> {
        (Feature::ALL.into_iter())
            .filter(|feature| self.supports(*feature))
            .collect()
    }

    /// The runtime whose [`RuntimeKind::as_str`] is exactly `word`.
    pub fn from_word(word: &str) -> Option<RuntimeKind> {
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
    /// Every runtime states every feature ([`RuntimeKind::supports`]).
    features: BTreeMap<RuntimeKind, BTreeMap<Feature, bool>>,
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
pub fn mcp_tool_name(server: &str, tool: &str) -> String {
    let names = &RUNTIMES.mcp_tools;
    let clean = |text: &str| text.replace(|c: char| !c.is_ascii_alphanumeric(), &names.separator);
    fill(
        &names.name,
        &[("server", &clean(server)), ("tool", &clean(tool))],
    )
}

/// What a runtime's ACP stream and session open show. The engine reads these, never the
/// runtime's name; an adapter states its own (`RuntimeAdapter::stream`).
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
            let stated = self.features.get(&kind);
            for feature in Feature::ALL {
                ensure!(
                    stated.is_some_and(|stated| stated.contains_key(&feature)),
                    "{kind:?} does not state the feature {}",
                    feature.as_str()
                );
            }
            // Every import and every restart loads a session. It is declared so that the
            // handshake checks that the agent can.
            ensure!(
                self.features[&kind][&Feature::SessionLoad],
                "{kind:?} must have the feature {}: EVY cannot run a runtime without it",
                Feature::SessionLoad.as_str()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runtime_states_every_feature() {
        let whole: serde_json::Value = serde_json::from_str(RUNTIMES_JSON).unwrap();
        let validated = |json: &serde_json::Value| {
            RuntimesContract::deserialize(json)
                .map_err(anyhow::Error::from)
                .and_then(|contract| contract.validate())
        };
        validated(&whole).unwrap();
        for kind in RuntimeKind::ALL {
            for feature in Feature::ALL {
                let mut silent = whole.clone();
                let stated = silent["features"][kind.as_str()].as_object_mut().unwrap();
                let stated = stated.remove(feature.as_str()).unwrap();
                assert_eq!(kind.supports(feature), stated);
                assert_eq!(kind.features().contains(&feature), stated);
                let error = validated(&silent).unwrap_err().to_string();
                assert!(error.contains(feature.as_str()), "{error}");
            }
        }
    }

    #[test]
    fn a_runtime_that_cannot_load_sessions_is_rejected() {
        for kind in RuntimeKind::ALL {
            let mut json: serde_json::Value = serde_json::from_str(RUNTIMES_JSON).unwrap();
            json["features"][kind.as_str()]["session_load"] = false.into();
            let contract = RuntimesContract::deserialize(&json).unwrap();
            let error = contract.validate().unwrap_err().to_string();
            assert!(
                error.contains("must have the feature session_load"),
                "{error}"
            );
        }
    }
}
