//! What the app sees of the model the agents use.

use std::collections::BTreeMap;

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use serde::{Deserialize, Serialize};

use crate::config::{ModelSettings, SetBy};

/// A model and the server it is on. `Default`: no engine said which yet.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelPair {
    pub address: String,
    /// The one EVY makes its copy of, when the server is on this computer.
    pub model: String,
}

/// Which model the agents use, and whether I can give them EVY's now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct ModelUse {
    /// What EVY uses.
    pub pair: ModelPair,
    pub set_by: SetBy,
    /// What the profile of each agent names, as last read, with the address of its server. An agent
    /// without a profile is not here.
    pub profiles: BTreeMap<RuntimeKind, ModelBinding>,
    /// The agents whose profile names another model than EVY's, each with what it names.
    pub others: BTreeMap<RuntimeKind, ModelBinding>,
    /// Why [`Command::UseEvysModel`](super::Command::UseEvysModel) is refused now, in the words I
    /// read. `None`: it is not.
    pub no_change: Option<String>,
    /// Why the last change was not made.
    pub failed: Option<String>,
    /// The models at the address I named last.
    pub listed: Option<ListedModels>,
    /// The pair I chose, until it is used.
    pub change: Option<PairChange>,
    /// Why [`Command::ChangeModel`](super::Command::ChangeModel) is refused now, in the words I read.
    pub no_pair_change: Option<String>,
}

/// What I asked with [`Command::ListModels`](super::Command::ListModels).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListedModels {
    /// The address as I typed it.
    pub asked: String,
    /// The one EVY asks, and uses if I choose it.
    pub address: String,
    /// The host in `address`, when that is another computer: what a model there is asked leaves this one.
    pub elsewhere: Option<String>,
    pub found: Found,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Found {
    Asking,
    Models {
        models: Vec<String>,
        /// The ones that are EVY's default on this or another computer.
        defaults: Vec<String>,
        /// The one to choose, unless I say otherwise.
        proposed: Option<String>,
    },
    /// Why there is no list.
    Failed(String),
}

/// A change to `pair`. EVY checks it while `failed` is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PairChange {
    pub pair: ModelPair,
    /// Why it is not used.
    pub failed: Option<String>,
}

impl ModelPair {
    pub(crate) fn of(model: &ModelSettings) -> ModelPair {
        ModelPair {
            address: model.ollama().base(),
            model: model.base().to_owned(),
        }
    }
}

impl ModelUse {
    /// EVY uses the pair of `model` from now on.
    pub(crate) fn show(&mut self, model: &ModelSettings) {
        self.pair = ModelPair::of(model);
        self.set_by = model.set_by();
    }
}
