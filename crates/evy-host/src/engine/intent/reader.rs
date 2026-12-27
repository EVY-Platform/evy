//! The host's three questions to a model: what the owner asked for in a turn, what a web page is
//! about, and whether a message sent during a task is about that task.
//!
//! Every question is a new conversation with a versioned prompt and reply schema
//! (`config/contracts/intent.json`, `config/contracts/page-subject.json`,
//! `config/contracts/steer.json`), and goes to the provider I chose for its layer ([`super::provider`]).

use std::time::Duration;

use async_trait::async_trait;
use evy_contracts::fill;
use serde::de::DeserializeOwned;

use super::contract::{INTENT, PAGE_SUBJECT, PageSubjectReply};
use super::ollama::OllamaAnswers;
use super::provider::{MaxBytes, Providers};
use super::steer::{STEER, SteerQuestion, SteerReader, SteerReading, SteerReply};
use super::{Candidates, Failure, IntentExtractor, PageNamer, PageQuestion, quoted_spans};
use crate::config::{IntentSettings, PageSubjectSettings, Settings, SteerSettings};
use crate::engine::policy::table::PERMISSIONS;
use crate::model::check::ModelTarget;
use crate::model::claude::Claude;
use crate::text::head;

/// Asks each question of the provider chosen for its layer.
pub(crate) struct ModelReader {
    providers: Providers,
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
            providers: Providers::chosen(settings.model().layers(), local, claude),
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
        let model = settings.model().clone().all_local();
        let settings = settings.clone().with_model(model);
        let mut reader = ModelReader::with(local, &settings, claude.clone());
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
        let reply = (self.providers.permissions)
            .answer(&INTENT.chat(), user_turn(message), max_bytes, *timeout)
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
        let reply = (self.providers.permissions)
            .answer(&PAGE_SUBJECT.chat(), user, max_bytes, self.page.timeout)
            .await?;
        let named: PageSubjectReply = parsed(&reply)?;
        if !PERMISSIONS.vocabulary.subjects().contains(&named.subject) {
            return Err(Failure::InvalidReply);
        }
        Ok(named.subject)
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
        (self.providers.steering)
            .answer(&STEER.chat(), user, max_bytes, self.steer.timeout)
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
