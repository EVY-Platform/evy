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
    /// The agents whose profile names another model than EVY's, each with what it names.
    pub others: BTreeMap<RuntimeKind, ModelBinding>,
    /// Why [`Command::UseEvysModel`](super::Command::UseEvysModel) is refused now, in the words I
    /// read. `None`: it is not.
    pub no_change: Option<String>,
    /// Why the last change was not made.
    pub failed: Option<String>,
}

impl ModelUse {
    /// EVY uses the pair of `model` from now on.
    pub(crate) fn show(&mut self, model: &ModelSettings) {
        self.pair = ModelPair {
            address: model.ollama().base(),
            model: model.base().to_owned(),
        };
        self.set_by = model.set_by();
    }
}
