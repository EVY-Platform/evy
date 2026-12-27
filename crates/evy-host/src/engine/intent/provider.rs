//! Who answers the host's own questions. Each question is asked through one [`Provider`], whatever is
//! behind it, and [`Providers`] is the one place that says which provider a layer has.
//!
//! The chat is not asked here: there an agent answers, and its profile names the model
//! (`crate::runtime::profiles`). A new source is a [`Source`], its [`Provider`], and the part of EVY
//! that has to work for it.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use evy_contracts::answers::{Layer, Source};
use evy_contracts::parts::PartId;

use super::Failure;
use super::contract::Chat;
use crate::config::claude::LayerModels;
use crate::model::claude::{Claude, ClaudeFault, Question};

/// What a question and its answer may be at most.
#[derive(Clone, Copy)]
pub(super) struct MaxBytes {
    pub request: usize,
    pub response: usize,
}

/// One that answers questions, each in a new conversation and without tools.
#[async_trait]
pub(super) trait Provider: Send + Sync {
    /// The reply to `user` under `chat`, as JSON text. A question or a reply over its size of
    /// `max_bytes` is a failure; neither is ever shortened.
    async fn answer(
        &self,
        chat: &Chat<'_>,
        user: String,
        max_bytes: MaxBytes,
        timeout: Duration,
    ) -> Result<String, Failure>;
}

/// The provider of each of the host's own questions.
pub(super) struct Providers {
    pub permissions: Arc<dyn Provider>,
    pub steering: Arc<dyn Provider>,
}

impl Providers {
    /// Those I chose, of the one for each source. One never stands in for another.
    pub(super) fn chosen(
        layers: &LayerModels,
        local: impl Provider + 'static,
        claude: impl Provider + 'static,
    ) -> Providers {
        let local: Arc<dyn Provider> = Arc::new(local);
        let claude: Arc<dyn Provider> = Arc::new(claude);
        let of = |layer| match layers.source(layer) {
            Source::Local => local.clone(),
            Source::Claude => claude.clone(),
        };
        Providers {
            permissions: of(Layer::Permissions),
            steering: of(Layer::Steering),
        }
    }
}

/// The part of EVY that has to work for the answers of `source`.
pub(crate) fn part_of(source: Source) -> PartId {
    match source {
        Source::Local => PartId::LocalModel,
        Source::Claude => PartId::Claude,
    }
}

#[async_trait]
impl Provider for Claude {
    async fn answer(
        &self,
        chat: &Chat<'_>,
        user: String,
        max_bytes: MaxBytes,
        timeout: Duration,
    ) -> Result<String, Failure> {
        let system = chat.system.join("\n");
        if system.len() + user.len() > max_bytes.request {
            return Err(Failure::OversizedRequest);
        }
        let question = Question {
            system: &system,
            user: &user,
            schema: chat.schema,
        };
        let answer = self.ask(question, timeout).await?.to_string();
        if answer.len() > max_bytes.response {
            return Err(Failure::OversizedReply);
        }
        Ok(answer)
    }
}

impl From<ClaudeFault> for Failure {
    fn from(fault: ClaudeFault) -> Failure {
        match fault {
            ClaudeFault::NoProgram { .. } => Failure::MissingWeights,
            ClaudeFault::Refused(_) => Failure::Unreachable,
            ClaudeFault::Late => Failure::Timeout,
            ClaudeFault::TooLong => Failure::OversizedReply,
            ClaudeFault::WrongAnswer => Failure::InvalidReply,
        }
    }
}
