//! What the host and the app both say of an installed tool.

use std::path::PathBuf;

use serde::Serialize;

crate::wire_enum! {
    /// Who installed a tool.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Source {
        /// It was there before EVY looked.
        Found => "found",
        InstalledByEvy => "installed_by_evy",
    }
}

/// What EVY does with a tool now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum ToolActivity {
    #[default]
    Idle,
    /// It is asked for, and starts once nothing else runs.
    Waiting,
    Checking,
    Installing {
        step: String,
    },
    Updating {
        step: String,
    },
    /// The update failed, and the version before it is put back.
    GoingBack {
        step: String,
    },
    Removing,
}

/// Whether a tool has a newer version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum UpdateState {
    UpToDate,
    /// There is one, and EVY can install it.
    Available,
    /// There is one, and EVY cannot install it over this copy.
    NotByEvy {
        reason: String,
    },
    /// The version that is there, or the latest one, is not known.
    Unknown,
}

/// What I can have EVY do with a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAction {
    Install,
    Update,
    Remove,
}

/// A tool of `config/dependencies.json` as the app shows it. The host decides what I can do with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolView {
    /// Its name in `config/dependencies.json`.
    pub tool: String,
    pub label: String,
    /// What it can be used for, e.g. `agent_runtime`. Empty for a tool that only others need.
    pub purposes: Vec<&'static str>,
    /// `None`: it is not installed, or was not looked for yet.
    pub program: Option<PathBuf>,
    pub version: Option<String>,
    pub source: Option<Source>,
    /// EVY uses it now, or something it uses needs it.
    pub in_use: bool,
    /// The latest version its makers published, as last looked up.
    pub latest: Option<String>,
    /// When that was looked up.
    pub checked_at_ms: Option<i64>,
    pub update: UpdateState,
    pub activity: ToolActivity,
    /// What to tell me of the last look, check, install, update or removal, if it failed.
    pub failure: Option<String>,
    /// What I can have EVY do with it at the moment.
    pub actions: Vec<ToolAction>,
}

impl ToolView {
    pub fn can(&self, action: ToolAction) -> bool {
        self.actions.contains(&action)
    }
}
