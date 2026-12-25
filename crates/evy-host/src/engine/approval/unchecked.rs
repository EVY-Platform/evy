//! Which check of a held step could not be made, why, and what the chat says of the task it ends.

use crate::engine::texts::TEXT;

/// The check of a held step that could not be made.
#[derive(Clone, Copy, Debug)]
pub(super) enum Unmade {
    /// Its score, after a second try.
    Score,
    /// Its score, before the step's deadline.
    ScoreInTime,
    /// Any score: the classifier did not start, or failed.
    AnyScore,
    /// Its score: its facts give the classifier no inputs.
    Inputs,
}

impl Unmade {
    /// What the chat says of the task that ended.
    pub(super) fn told(self) -> &'static str {
        let texts = &TEXT.unchecked;
        match self {
            Unmade::Score => &texts.score,
            Unmade::ScoreInTime => &texts.score_in_time,
            Unmade::AnyScore => &texts.any_score,
            Unmade::Inputs => &texts.inputs,
        }
    }
}

/// A part of EVY that a check needs.
#[derive(Clone, Copy, Debug)]
pub(super) enum Part {
    Classifier,
}

/// Why a check could not be made.
#[derive(Clone, Copy, Debug)]
pub(super) enum Cause {
    /// The part itself did not answer.
    Prerequisite(Part),
    /// Nothing is wrong with the part: what it was asked or what it answered cannot be used.
    Unusable,
}

pub(super) const CLASSIFIER: Cause = Cause::Prerequisite(Part::Classifier);

impl Cause {
    /// For the log.
    pub(super) fn words(self) -> &'static str {
        match self {
            Cause::Prerequisite(Part::Classifier) => "the classifier did not answer",
            Cause::Unusable => "the check cannot be made for this step",
        }
    }
}
