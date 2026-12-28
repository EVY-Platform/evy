//! What became of the steps of a task before it paused, as its saved rows and the permission store tell
//! it. [`super::recover`] acts on it.

use std::collections::BTreeMap;

use serde_json::Value;

use super::facts::Shown;
use super::operations::State;
use super::texts::TEXT;
use crate::digest::sha256_hex;
use crate::store::operations::TaskStep;

/// The answers to the question about an unsure change, as they are saved.
pub(super) const REPEAT: &str = "repeat";
pub(super) const SKIP: &str = "skip";

/// What tells one step from another: its tool and its arguments, whatever the order of their names.
pub(super) fn step_digest(tool: &str, arguments: &Value) -> String {
    sha256_hex(
        Value::from(vec![Value::from(tool), arguments.clone()])
            .to_string()
            .as_bytes(),
    )
}

/// The step in the words I am asked about it with.
pub(super) fn step_words(tool: &str, shown: &Shown) -> String {
    match shown {
        Shown::Command { command, .. } => command.clone(),
        Shown::File { path } => format!("{tool} {path}"),
        Shown::Page { url, .. } => format!("{tool} {url}"),
        Shown::Note { text } => format!("{tool} {text}"),
        Shown::Account(step) => TEXT.account_steps.words(tool, step),
        Shown::Tool | Shown::Unknown => tool.to_owned(),
    }
}

/// What became of a step whose agent was stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    NotStarted,
    Done,
    /// The tool itself said so, and the agent saw it.
    Failed,
    Unsure,
}

pub(super) fn ended(step: &TaskStep, recorded: Option<State>) -> Ended {
    match recorded {
        _ if step.result.is_some() => Ended::Done,
        _ if step.unsure => Ended::Unsure,
        None => Ended::NotStarted,
        Some(State::Completed) => Ended::Done,
        Some(State::Failed) => Ended::Failed,
        Some(State::Dispatching | State::Unknown) => Ended::Unsure,
    }
}

/// What holds for a change that is asked for again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Again<'a> {
    /// An ordinary step.
    Open,
    Done,
    /// `operation` may have happened, and I did not say what to do.
    Unsure {
        operation: &'a str,
    },
    Repeat,
    Skip,
}

/// What holds for each change of `steps`, by its digest, in the order each was last asked for.
pub(super) fn changes(steps: &[(TaskStep, Ended)]) -> Vec<(&TaskStep, Again<'_>)> {
    let mut last: BTreeMap<&str, (&TaskStep, Again<'_>)> = BTreeMap::new();
    for (step, ended) in steps.iter().filter(|(step, _)| !step.reads) {
        let before = last
            .get(step.digest.as_str())
            .map_or(Again::Open, |(_, a)| *a);
        let again = match (ended, step.answer.as_deref()) {
            // The repeat I asked for was made, and the agent saw how it failed.
            (Ended::Failed, _) if before == Again::Repeat => Again::Open,
            (Ended::NotStarted | Ended::Failed, _) => before,
            (Ended::Done, _) => Again::Done,
            (Ended::Unsure, Some(REPEAT)) => Again::Repeat,
            (Ended::Unsure, Some(_)) => Again::Skip,
            (Ended::Unsure, None) => Again::Unsure {
                operation: &step.operation,
            },
        };
        last.insert(&step.digest, (step, again));
    }
    let mut changes: Vec<_> = last.into_values().collect();
    changes.sort_by_key(|(step, _)| step.position);
    changes
}

/// What EVY's own tools answered in `steps`, each with the digest of its call.
pub(super) fn own_answers(steps: &[(TaskStep, Ended)]) -> Vec<(String, Value)> {
    let answered =
        (steps.iter()).filter_map(|(step, _)| Some((step.digest.clone(), step.result.clone()?)));
    answered.collect()
}
