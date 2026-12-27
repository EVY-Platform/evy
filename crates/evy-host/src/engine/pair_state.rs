//! The model I am choosing: the list I asked for and the change that is on its way, to another address
//! and model ([`super::pair`]) or of where one use gets its answers ([`super::source_change`]).

use evy_contracts::answers::{Layer, Source};

use super::turn_state::AbortOnDrop;
use crate::config::ModelSettings;
use crate::config::endpoints::OllamaOrigin;

#[derive(Default)]
pub(super) struct Choosing {
    /// The list of models that is waited for.
    pub(super) listing: Option<(u64, OllamaOrigin)>,
    /// Nothing else starts, stops or uses an agent until it is over.
    pub(super) change: Option<Change>,
}

pub(super) struct Change {
    pub(super) op: u64,
    pub(super) of: ChangeOf,
    pub(super) stage: Stage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChangeOf {
    /// The address and the model.
    Pair,
    /// Where this use gets its answers.
    Source(Layer, Source),
}

pub(super) enum Stage {
    Checking {
        _check: AbortOnDrop,
    },
    /// It works, as `model` calls it. It is used as soon as no agent starts and no tool changes.
    Checked {
        model: Box<ModelSettings>,
    },
}

/// What a task tells of the operation `op`. An error is in the words I read.
pub(super) enum PairMsg {
    Listed {
        op: u64,
        result: Result<Vec<String>, String>,
    },
    Checked {
        op: u64,
        result: Result<Box<ModelSettings>, String>,
    },
}

impl Choosing {
    /// The change `op`, while its check runs.
    pub(super) fn checking(&mut self, op: u64) -> Option<&mut Change> {
        self.change
            .as_mut()
            .filter(|change| change.op == op && matches!(change.stage, Stage::Checking { .. }))
    }

    /// The model that works, for whoever uses it now: the change is over with that.
    pub(super) fn take_checked(&mut self) -> Option<(ChangeOf, Box<ModelSettings>)> {
        let checked = |change: &mut Change| matches!(change.stage, Stage::Checked { .. });
        let change = self.change.take_if(checked)?;
        match change.stage {
            Stage::Checked { model } => Some((change.of, model)),
            Stage::Checking { .. } => None,
        }
    }
}
