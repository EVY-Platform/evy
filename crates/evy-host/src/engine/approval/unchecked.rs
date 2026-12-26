//! Which check of a held step could not be made, why, and what the chat says of the task it ends.

use std::borrow::Cow;

use evy_contracts::fill;

use crate::engine::intent::Failure;
use crate::engine::texts::TEXT;

/// The check of a held step that could not be made.
#[derive(Clone, Debug)]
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
    /// The reading of my request.
    Request,
    /// None was begun, since a part EVY needs is not ready, as these words say.
    Blocked(String),
}

impl Unmade {
    /// What the chat says of the task that ended.
    pub(super) fn told(self) -> Cow<'static, str> {
        let texts = &TEXT.unchecked;
        let text = match self {
            Unmade::Score => &texts.score,
            Unmade::ScoreInTime => &texts.score_in_time,
            Unmade::AnyScore => &texts.any_score,
            Unmade::Inputs => &texts.inputs,
            Unmade::Page => &texts.page,
            Unmade::PageInTime => &texts.page_in_time,
            Unmade::Request => &texts.request,
            Unmade::Blocked(why) => return fill(&texts.blocked, &[("why", &why)]).into(),
        };
        text.into()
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
    /// Nothing is wrong with the part: what it was asked or what it answered cannot be used.
    Unusable,
    /// A part EVY needs is not ready.
    Blocked,
}

pub(super) const CLASSIFIER: Cause = Cause::Prerequisite(Part::Classifier);

impl From<Failure> for Cause {
    fn from(failure: Failure) -> Cause {
        if failure.is_of_the_model() {
            Cause::Prerequisite(Part::Model)
        } else {
            Cause::Unusable
        }
    }
}

impl Cause {
    /// For the log.
    pub(super) fn words(self) -> &'static str {
        match self {
            Cause::Prerequisite(Part::Classifier) => "the classifier did not answer",
            Cause::Prerequisite(Part::Model) => "the model did not answer",
            Cause::Blocked => "a part EVY needs is not ready",
            Cause::Unusable => "what the check needs cannot be used",
        }
    }
}
