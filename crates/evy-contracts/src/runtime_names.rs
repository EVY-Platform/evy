//! What the whole host calls the agent runtimes, their native tool groups and the browsers those
//! drive, with what `config/contracts/runtimes.json` says of each runtime. The adapters behind
//! the names are in `evy_host::runtime`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{fill, load, placeholders, version};

crate::wire_enum! {
    /// The wire name is the stable id: settings values, `runtime_sessions.runtime`, CLI
    /// `--runtime`, tool in `config/dependencies.json`.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum RuntimeKind {
        Pi => "pi",
        Hermes => "hermes",
    }
}

/// The model a runtime runs, as its profile names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelBinding {
    pub provider: String,
    pub model: String,
    /// `None`: the profile names none, so the runtime uses its provider's.
    pub address: Option<String>,
    /// In tokens. `None`: the runtime works it out.
    pub context: Option<u64>,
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
        /// `session/load`, which reopens a chat after a restart or an import. EVY runs no runtime
        /// without it.
        SessionLoad => "session_load",
    }
}

/// The features one version of a runtime has. Empty while no version is known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Features(BTreeSet<Feature>);

impl Features {
    pub fn has(&self, feature: Feature) -> bool {
        self.0.contains(&feature)
    }

    /// In the order of [`Feature::ALL`].
    pub fn iter(&self) -> impl Iterator<Item = Feature> {
        self.0.iter().copied()
    }
}

impl FromIterator<Feature> for Features {
    fn from_iter<T: IntoIterator<Item = Feature>>(features: T) -> Features {
        Features(features.into_iter().collect())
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

    /// The tool of `config/dependencies.json` whose version decides which features this runtime has.
    pub fn features_program(self) -> &'static str {
        &RUNTIMES.features[&self].program
    }

    /// The first version of [`Self::features_program`] with `feature`; `None` when no release has it.
    pub fn first_with(self, feature: Feature) -> Option<&'static str> {
        RUNTIMES.features[&self].first(feature)
    }

    /// What EVY uses of this runtime when its [`Self::features_program`] is of `version`. The contract
    /// decides, not what the agent advertises.
    pub fn features_at(self, version: &str) -> Result<Features> {
        RUNTIMES.features[&self].at(version)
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
    features: BTreeMap<RuntimeKind, FeatureTable>,
    pub streams: BTreeMap<RuntimeKind, StreamFacts>,
}

/// From which version on one runtime has each feature. It states every feature.
#[derive(Debug, Deserialize)]
struct FeatureTable {
    program: String,
    /// `None`: no release has it.
    #[serde(flatten)]
    since: BTreeMap<Feature, Option<String>>,
}

impl FeatureTable {
    fn first(&self, feature: Feature) -> Option<&str> {
        self.since[&feature].as_deref()
    }

    fn at(&self, version: &str) -> Result<Features> {
        // Read also where no feature has a first version to compare it with.
        version::parts(version)?;
        let mut there = BTreeSet::new();
        for feature in Feature::ALL {
            if let Some(first) = self.first(feature)
                && version::at_least(version, first)?
            {
                there.insert(feature);
            }
        }
        Ok(Features(there))
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.program.is_empty(), "no program is named");
        for feature in Feature::ALL {
            let name = feature.as_str();
            let first = (self.since.get(&feature))
                .with_context(|| format!("the feature {name} is not stated"))?;
            if let Some(first) = first {
                version::parts(first).with_context(|| format!("the first version of {name}"))?;
            }
        }
        // Every import and every restart loads a session.
        let needed = Feature::SessionLoad;
        ensure!(
            self.first(needed).is_some(),
            "{} must have a first version: EVY cannot run a runtime without it",
            needed.as_str()
        );
        Ok(())
    }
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
            let features = self.features.get(&kind);
            (features.with_context(|| format!("no features for {kind:?}"))?)
                .validate()
                .with_context(|| format!("the features of {kind:?}"))?;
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
    use serde_json::{Value, json};

    use super::*;

    /// Why the packaged file does not load once `edit` changed Pi's features.
    fn refused(edit: impl FnOnce(&mut Value)) -> String {
        let mut file: Value = serde_json::from_str(RUNTIMES_JSON).unwrap();
        edit(&mut file["features"]["pi"]);
        let loaded = RuntimesContract::deserialize(&file)
            .map_err(anyhow::Error::from)
            .and_then(|contract| contract.validate());
        format!("{:#}", loaded.unwrap_err())
    }

    /// Hermes got `session_close` in 1.0.8, its last feature so far.
    #[test]
    fn a_feature_is_on_from_its_first_version() {
        let close = Feature::SessionClose;
        for (version, on) in [
            ("0.9.0", false),
            ("1.0.7", false),
            ("1.0.8", true),
            ("1.0.8-rc.1", true),
            ("1.0.10", true),
            ("2.0.0", true),
        ] {
            let features = RuntimeKind::Hermes.features_at(version).unwrap();
            assert_eq!(features.has(close), on, "{version}");
            assert!(features.has(Feature::SessionLoad), "{version}");
        }
        for kind in RuntimeKind::ALL {
            for feature in Feature::ALL {
                let Some(first) = kind.first_with(feature) else {
                    continue;
                };
                assert!(kind.features_at(first).unwrap().has(feature), "{first}");
            }
            assert_eq!(kind.features_at("0.0.1").unwrap(), Features::default());
            assert!(kind.features_at("latest").is_err());
        }
    }

    #[test]
    fn a_feature_no_release_has_is_off_at_any_version() {
        let hermes = RuntimeKind::Hermes;
        assert_eq!(hermes.first_with(Feature::Steering), None);
        for version in ["0.0.1", "1.1.1", "999.0.0"] {
            let features = hermes.features_at(version).unwrap();
            assert!(!features.has(Feature::Steering), "{version}");
        }
    }

    #[test]
    fn every_runtime_states_every_feature() {
        for feature in Feature::ALL {
            let name = feature.as_str();
            let silent = refused(|features| {
                features.as_object_mut().unwrap().remove(name).unwrap();
            });
            assert!(silent.contains(name), "{silent}");
            let odd = refused(|features| features[name] = json!("latest"));
            assert!(odd.contains(name) && odd.contains("latest"), "{odd}");
        }
        let unknown = refused(|features| features["flying"] = json!("1.0.0"));
        assert!(unknown.contains("flying"), "{unknown}");
        let unnamed = refused(|features| features["program"] = json!(""));
        assert!(unnamed.contains("no program"), "{unnamed}");
    }

    #[test]
    fn a_runtime_that_cannot_load_sessions_is_rejected() {
        let error = refused(|features| features["session_load"] = Value::Null);
        assert!(error.contains("session_load must have"), "{error}");
    }
}
