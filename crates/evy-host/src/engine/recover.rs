//! What a task asked to do, kept in the chat store until the task ends, so that a step that was done is
//! not done twice. The permission store records each step too, but not of which task it is.

use serde_json::Value;

use super::Core;
use super::facts::Shown;
use super::operations::only_reads;
use super::policy::Operation;
use crate::config::Component;
use crate::digest::sha256_hex;
use crate::store::Link;

/// What tells one step from another: its tool and its arguments, whatever the order of their names.
fn step_digest(tool: &str, arguments: &Value) -> String {
    sha256_hex(
        Value::from(vec![Value::from(tool), arguments.clone()])
            .to_string()
            .as_bytes(),
    )
}

/// The step in the words I am asked about it with.
fn step_words(tool: &str, shown: &Shown) -> String {
    match shown {
        Shown::Command { command, .. } => command.clone(),
        Shown::File { path } => format!("{tool} {path}"),
        Shown::Page { url, .. } => format!("{tool} {url}"),
        Shown::Tool | Shown::Unknown => tool.to_owned(),
    }
}

impl Core {
    /// Saves that the running task asked for `op`: whether it is saved. Before the step is recorded as
    /// dispatched, so a step that has no record did not start.
    pub(super) fn link_step(&self, op: &Operation, tool: &str, shown: &Shown) -> bool {
        let Some(turn) = self.turn.as_ref() else {
            return false;
        };
        let max = self.config.settings.engine().acp.limits.clip_bytes;
        let linked = self.store.link_operation(&Link {
            operation: op.id(),
            turn_id: &turn.turn_id,
            tool,
            digest: &step_digest(tool, op.parameters()),
            step: &crate::text::clip(&step_words(tool, shown), max),
            reads: only_reads(op),
        });
        if let Err(e) = &linked {
            self.chat_store_said(Component::Engine, e);
        }
        linked.is_ok()
    }
}
