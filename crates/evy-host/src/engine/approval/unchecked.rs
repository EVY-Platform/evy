//! Which check of a held step could not be made, why, and what the chat says of the task it ends.

use crate::engine::intent::Failure;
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
    /// Its page's subject, after a second try.
    Page,
    /// Its page's subject, before the step's deadline.
    PageInTime,
    /// The reading of my request, after a second try or before the step's deadline.
    Request,
}

impl Unmade {
    /// What the chat says of the task that ended.
    pub(super) fn told(self, cause: Cause) -> &'static str {
        let texts = &TEXT.unchecked;
        match self {
            Unmade::Score => &texts.score,
            Unmade::ScoreInTime => &texts.score_in_time,
            Unmade::AnyScore => &texts.any_score,
            Unmade::Inputs => &texts.inputs,
            Unmade::Page => &texts.page,
            Unmade::PageInTime => &texts.page_in_time,
            Unmade::Request => match cause {
                Cause::Prerequisite(_) => &texts.request_unanswered,
                Cause::Elsewhere => &texts.request_not_asked,
                Cause::Unusable => &texts.request,
            },
        }
    }
}

/// A part of EVY that a check needs.
#[derive(Clone, Copy, Debug)]
pub(super) enum Part {
    Classifier,
    /// The agent's own model, which reads my request and names pages.
    Model,
}

/// Why a check could not be made.
#[derive(Clone, Copy, Debug)]
pub(super) enum Cause {
    /// The part itself did not answer.
    Prerequisite(Part),
    /// The model's address is not this computer's, so it was not asked.
    Elsewhere,
    /// Nothing is wrong with the part: what it was asked or what it answered cannot be used.
    Unusable,
}

pub(super) const CLASSIFIER: Cause = Cause::Prerequisite(Part::Classifier);

impl From<Failure> for Cause {
    fn from(failure: Failure) -> Cause {
        match failure {
            Failure::NotLoopback => Cause::Elsewhere,
            Failure::Unreachable
            | Failure::MissingWeights
            | Failure::Unsupported
            | Failure::Timeout => Cause::Prerequisite(Part::Model),
            Failure::OversizedReply
            | Failure::InvalidReply
            | Failure::InvalidEvidence
            | Failure::Truncated
            | Failure::OversizedRequest => Cause::Unusable,
        }
    }
}

impl Cause {
    /// For the log.
    pub(super) fn words(self) -> &'static str {
        match self {
            Cause::Prerequisite(Part::Classifier) => "the classifier did not answer",
            Cause::Prerequisite(Part::Model) => "the model did not answer",
            Cause::Elsewhere => "the model's address is not this computer's",
            Cause::Unusable => "what the check needs cannot be used",
        }
    }
}
