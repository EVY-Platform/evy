//! The uses EVY has for a model, and the source that answers each.

use serde::Serialize;

use crate::wire_enum;

wire_enum! {
    /// A use of a model that has a choice of its own.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
    pub enum Layer {
        /// The agent's own model, in Pi and in Hermes.
        Chat => "chat",
        /// Reads what I asked for and names what a web page is about, which decide what a step may do.
        Permissions => "permissions",
        /// Reads whether a message sent during a task is about it.
        Steering => "steering",
    }
}

wire_enum! {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
    pub enum Source {
        Local => "local",
        Claude => "claude",
    }
}

/// Where a layer gets its answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub source: Source,
    /// The variable that says so. What a variable says, only it changes.
    pub set_by: Option<&'static str>,
}
