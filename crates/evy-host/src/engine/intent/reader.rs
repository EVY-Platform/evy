//! The host's three questions to a model: what the owner asked for in a turn, what a web page is
//! about, and whether a message sent during a task is about that task.
//!
//! Every question is a new conversation with a versioned prompt and reply schema
//! (`config/contracts/intent.json`, `config/contracts/page-subject.json`,
//! `config/contracts/steer.json`). The local model answers it on this computer. In a development
//! build whose owner chose Claude for the layer, the question goes to Anthropic instead. One model
//! never stands in for the other.

use std::time::Duration;

use async_trait::async_trait;
use evy_contracts::fill;
use serde::de::DeserializeOwned;

use super::contract::{Chat, INTENT, PAGE_SUBJECT, PageSubjectReply};
use super::ollama::{MaxBytes, OllamaAnswers};
use super::steer::{STEER, SteerQuestion, SteerReader, SteerReading, SteerReply};
use super::{Candidates, Failure, IntentExtractor, PageNamer, PageQuestion, quoted_spans};
use crate::config::claude::{Layer, LayerModels};
use crate::config::{IntentSettings, PageSubjectSettings, Settings, SteerSettings};
use crate::engine::policy::table::PERMISSIONS;
use crate::model::check::ModelTarget;
use crate::model::claude::{Claude, ClaudeFault, Question};
use crate::text::head;

/// Asks each question of the model chosen for its layer.
pub(crate) struct ModelReader {
    local: OllamaAnswers,
    claude: Claude,
    layers: LayerModels,
    intent: IntentSettings,
    page: PageSubjectSettings,
    steer: SteerSettings,
}

impl ModelReader {
    pub(crate) fn new(settings: &Settings, claude: Claude) -> ModelReader {
        ModelReader::with(OllamaAnswers::new(settings), settings, claude)
    }

    pub(super) fn with(local: OllamaAnswers, settings: &Settings, claude: Claude) -> ModelReader {
        let engine = settings.engine();
        ModelReader {
            local,
            claude,
            layers: settings.model().layers().clone(),
            intent: engine.intent.clone(),
            page: engine.page_subject.clone(),
            steer: engine.steer.clone(),
        }
    }

    /// Reads requests with `target`, for its full check, and waits for `ceiling`.
    pub(crate) fn for_check(
        settings: &Settings,
        target: &ModelTarget,
        claude: &Claude,
        ceiling: Duration,
    ) -> ModelReader {
        let local = OllamaAnswers::of_target(settings, target);
        let mut reader = ModelReader::with(local, settings, claude.clone());
        reader.layers = reader.layers.all_local();
        reader.intent.timeout = ceiling;
        reader
    }

    /// Extract the owner's request. A message that cannot be sent whole is a failure
    /// ([`Failure::OversizedRequest`]) and is never shortened. Every piece of evidence in the reply must
    /// be the owner's own words. A failure is its reason code only.
    pub(crate) async fn run(&self, message: &str) -> Result<Candidates, Failure> {
        let IntentSettings { limits, timeout } = &self.intent;
        let max_bytes = MaxBytes {
            request: limits.max_request_bytes,
            response: limits.max_response_bytes,
        };
        let reply = self
            .answer(
                Layer::Requests,
                &INTENT.chat(),
                user_turn(message),
                max_bytes,
                *timeout,
            )
            .await?;
        let candidates = Candidates::parse(&reply).map_err(|_invalid| Failure::InvalidReply)?;
        candidates
            .validate(message)
            .map_err(|_invalid| Failure::InvalidEvidence)?;
        Ok(candidates)
    }

    /// Name what the page is about: one word of `config/contracts/page-subject.json`'s schema
    /// (a permission category, or the unknown word).
    pub(crate) async fn name_page(&self, page: &PageQuestion) -> Result<String, Failure> {
        let limits = &self.page.limits;
        let user = page_turn(page, limits.max_field_bytes);
        let max_bytes = MaxBytes {
            request: limits.max_request_bytes,
            response: limits.max_response_bytes,
        };
        let reply = self
            .answer(
                Layer::Pages,
                &PAGE_SUBJECT.chat(),
                user,
                max_bytes,
                self.page.timeout,
            )
            .await?;
        let named: PageSubjectReply = parsed(&reply)?;
        if !PERMISSIONS.vocabulary.subjects().contains(&named.subject) {
            return Err(Failure::InvalidReply);
        }
        Ok(named.subject)
    }

    /// The model's reply to `user` under `chat`, as JSON text.
    async fn answer(
        &self,
        layer: Layer,
        chat: &Chat<'_>,
        user: String,
        max_bytes: MaxBytes,
        timeout: Duration,
    ) -> Result<String, Failure> {
        if self.layers.is_claude(layer) {
            ask_claude(&self.claude, chat, &user, max_bytes, timeout).await
        } else {
            self.local.answer(chat, user, max_bytes, timeout).await
        }
    }
}

/// As [`OllamaAnswers::answer`]: a question or an answer over its size is a failure.
async fn ask_claude(
    claude: &Claude,
    chat: &Chat<'_>,
    user: &str,
    max_bytes: MaxBytes,
    timeout: Duration,
) -> Result<String, Failure> {
    let system = chat.system.join("\n");
    if system.len() + user.len() > max_bytes.request {
        return Err(Failure::OversizedRequest);
    }
    let question = Question {
        system: &system,
        user,
        schema: chat.schema,
    };
    let answer = claude.ask(question, timeout).await?.to_string();
    if answer.len() > max_bytes.response {
        return Err(Failure::OversizedReply);
    }
    Ok(answer)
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

fn parsed<T: DeserializeOwned>(reply: &str) -> Result<T, Failure> {
    serde_json::from_str(reply).map_err(|_invalid| Failure::InvalidReply)
}

#[async_trait]
impl IntentExtractor for ModelReader {
    async fn extract(&self, message: String) -> Result<Candidates, Failure> {
        self.run(&message).await
    }
}

#[async_trait]
impl PageNamer for ModelReader {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        self.name_page(&page).await
    }
}

#[async_trait]
impl SteerReader for ModelReader {
    async fn read(&self, question: SteerQuestion) -> SteerReading {
        let limits = &self.steer.limits;
        let max_bytes = MaxBytes {
            request: limits.max_request_bytes,
            response: limits.max_response_bytes,
        };
        let user = STEER.user_turn(&question);
        self.answer(
            Layer::Steering,
            &STEER.chat(),
            user,
            max_bytes,
            self.steer.timeout,
        )
        .await
        .and_then(|reply| parsed::<SteerReply>(&reply))
        .map(|read| read.about)
        .into()
    }
}

/// The user turn of a naming: the address line, then the title line, each value cut to
/// `max_bytes` at a character boundary.
fn page_turn(page: &PageQuestion, max_bytes: usize) -> String {
    let u = &PAGE_SUBJECT.user;
    let cut = |text: &str| head(text, max_bytes).to_owned();
    let title = page
        .title
        .as_deref()
        .map_or_else(|| u.no_title.clone(), cut);
    [
        fill(&u.address, &[("address", &cut(&page.address))]),
        fill(&u.title, &[("title", &title)]),
    ]
    .join(&u.separator)
}

/// The user turn: the owner's message verbatim, then what the owner quoted, each as its own
/// section.
fn user_turn(message: &str) -> String {
    let u = &INTENT.user;
    let quoted: Vec<String> = quoted_spans(message)
        .into_iter()
        .map(|(start, end)| {
            let quote = message
                .get(start..end)
                .expect("quoted_spans returns char_indices positions");
            fill(&u.quoted_item, &[("text", quote)])
        })
        .collect();
    let quoted = if quoted.is_empty() {
        u.none.clone()
    } else {
        quoted.join("\n")
    };
    [
        fill(&u.message, &[("text", message)]),
        fill(&u.quoted, &[("items", &quoted)]),
        u.no_selections.clone(),
    ]
    .join(&u.separator)
}

#[cfg(test)]
mod tests;
