//! The parts EVY needs before anything goes out to an agent, how each is doing, and what holds the
//! work back. `config/parts.json` lists them.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::runtime_names::RuntimeKind;
use crate::{fill, load};

/// `config/contracts/repair-text.json`.
pub static REPAIR_TEXT: LazyLock<RepairText> = LazyLock::new(|| {
    let json = include_str!("../../../config/contracts/repair-text.json");
    load(("config/contracts/repair-text.json", json), |_| Ok(()))
});

/// What EVY tells me of its parts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairText {
    pub reasons: Reasons,
    pub steps: Steps,
    pub states: States,
}

/// Why a part does not work. Each goes on from the part's name.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reasons {
    /// Its check ran out of time.
    pub late: String,
    /// `{program}` was found there before.
    pub gone: String,
    /// `{address}`
    pub silent: String,
    /// `{error}`: the server's own words.
    pub refused: String,
    /// `{model}` and the `{address}` that does not have it.
    pub not_listed: String,
    pub wrong_answer: String,
    /// `{took}` and `{limit}`, in seconds.
    pub too_slow: String,
    /// The `{model}` only the agent's profile names does not work, for `{reason}`.
    pub agents_model: String,
    /// An agent refused to open a session, with this `{error}`.
    pub session: String,
}

/// How a part is, in a sentence that begins with its `{name}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct States {
    /// For `{reason}`.
    pub not_working: String,
    pub not_ready: String,
}

/// What is done for a part now, where nothing else says it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Steps {
    pub downloading: String,
    /// `{percent}` of it is there.
    pub downloading_part: String,
}

crate::wire_enum! {
    /// A part of `config/parts.json`.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum PartId {
        DataFolder => "data_folder",
        ChatStore => "chat_store",
        PermissionStore => "permission_store",
        Settings => "settings",
        Sync => "sync",
        Ollama => "ollama",
        LocalModel => "local_model",
        Classifier => "classifier",
        Pi => "agent.pi",
        Hermes => "agent.hermes",
    }
}

impl PartId {
    /// The part that is the agent `kind`.
    pub fn agent(kind: RuntimeKind) -> PartId {
        match kind {
            RuntimeKind::Pi => PartId::Pi,
            RuntimeKind::Hermes => PartId::Hermes,
        }
    }

    /// The agent the part is; `None` for any other part.
    pub fn as_agent(self) -> Option<RuntimeKind> {
        RuntimeKind::ALL
            .into_iter()
            .find(|kind| PartId::agent(*kind) == self)
    }
}

crate::wire_enum! {
    /// A kind of fix of a part. The list has only the names.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum FixKind {
        /// It is not there.
        Install => "install",
        /// It is there and does not work, and EVY installed it.
        Reinstall => "reinstall",
        /// The copy an update set aside.
        PutBack => "put_back",
        StartAgain => "start_again",
        DownloadAgain => "download_again",
        OtherAgent => "other_agent",
        TellMe => "tell_me",
    }
}

/// How a part is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum PartHealth {
    /// Its check runs, or waits for what the part needs. So does its install.
    Checking,
    /// Its full check passed for what is there now.
    Ready,
    Failed {
        /// Without the part's name.
        reason: String,
    },
}

/// Something a part can do without: it is shown with the part and never fails it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SubCheck {
    pub name: String,
    /// Why it does not work. `None`: it does.
    pub failure: Option<String>,
}

/// A part that is required now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PartStatus {
    pub id: PartId,
    /// What it is called in a sentence, e.g. "the model EVY thinks with".
    pub name: String,
    pub health: PartHealth,
    /// What is done for it now, e.g. a step of its install.
    pub step: Option<String>,
    /// The part whose check has to pass first.
    pub waits_for: Option<PartId>,
    pub sub_checks: Vec<SubCheck>,
    /// What the last full check that counts was asked for, e.g. a version.
    pub checked: Option<String>,
}

impl PartStatus {
    /// Its name as a sentence or a line begins with it.
    pub fn title(&self) -> String {
        let mut letters = self.name.chars();
        let first = letters.next().into_iter().flat_map(char::to_uppercase);
        first.chain(letters).collect()
    }

    /// Why it holds the work back, in a sentence without its full stop. `None` when it is ready.
    pub fn trouble(&self) -> Option<String> {
        let states = &REPAIR_TEXT.states;
        let name = self.title();
        match &self.health {
            PartHealth::Ready => None,
            PartHealth::Checking => Some(fill(&states.not_ready, &[("name", &name)])),
            PartHealth::Failed { reason } => {
                let values = [("name", &*name), ("reason", reason)];
                Some(fill(&states.not_working, &values))
            }
        }
    }
}

/// Why nothing goes out to an agent. When several hold, it is the first in this order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Blocked {
    Closing,
    /// A switch failed, and EVY goes back to `to`.
    SwitchingBack {
        to: RuntimeKind,
    },
    Switching {
        to: RuntimeKind,
    },
    Updating {
        /// The name messages use.
        tool: String,
    },
    /// Required parts that failed.
    Failed {
        parts: Vec<PartStatus>,
    },
    /// Required parts that are being checked.
    GettingReady {
        parts: Vec<PartStatus>,
    },
}
