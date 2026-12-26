//! What the app sees of the model the agents use.

use std::collections::BTreeMap;

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use serde::Serialize;

/// Which model the agents use, and whether I can give them EVY's now.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct ModelUse {
    /// The agents whose profile names another model than EVY's, each with what it names.
    pub others: BTreeMap<RuntimeKind, ModelBinding>,
    /// Why [`Command::UseEvysModel`](super::Command::UseEvysModel) is refused now, in the words I
    /// read. `None`: it is not.
    pub no_change: Option<String>,
    /// Why the last change was not made.
    pub failed: Option<String>,
}
