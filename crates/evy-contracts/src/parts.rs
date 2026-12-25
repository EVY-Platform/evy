//! The parts EVY needs before anything goes out to an agent, how each is doing, and what holds the
//! work back. `config/parts.json` lists them.

use serde::Serialize;

use crate::runtime_names::RuntimeKind;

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
