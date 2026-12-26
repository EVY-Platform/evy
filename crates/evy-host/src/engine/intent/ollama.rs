//! The local model's answers for the host, each one tool-free call to Ollama's native chat
//! endpoint: what the owner asked for in a turn, what a web page is about, and whether a message
//! sent during a task is about that task.
//!
//! All use the agent's model for this platform (`settings.model().id()`), so nothing is downloaded
//! or loaded twice. The model manager pulls it, this never does: with the model missing a call
//! fails as [`Failure::MissingWeights`].
//!
//! Every call is a new conversation with a versioned prompt and reply schema
//! (`config/contracts/intent.json`, `config/contracts/page-subject.json`,
//! `config/contracts/steer.json`), at temperature zero.

use std::net::IpAddr;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::{OLLAMA, fill};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use url::Host;

use super::{Candidates, IntentExtractor, PageNamer, PageQuestion, quoted_spans};
use crate::config::SteerSettings;
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::limits::IntentLimits;
use crate::config::{EngineSettings, ModelTiming, PageSubjectSettings, Settings};
use crate::engine::intent::Failure;
use crate::engine::intent::contract::{Chat, INTENT, PAGE_SUBJECT, PageSubjectReply};
use crate::engine::intent::steer::{STEER, SteerQuestion, SteerReader, SteerReading, SteerReply};
use crate::engine::policy::table::PERMISSIONS;
#[cfg(feature = "test-support")]
use crate::model::answers::TagsResponse;
use crate::text::head;

/// Whether the model can run here, without loading or pulling it.
#[cfg(feature = "test-support")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// `None` when the model is installed on a build that can run it.
    pub failure: Option<Failure>,
    /// The Ollama version, when it answered.
    pub version: Option<String>,
    /// The installed weights' digest, when they are installed.
    pub digest: Option<String>,
}

pub(crate) struct OllamaExtractor {
    origin: OllamaOrigin,
    model: String,
    /// In tokens. A request that could exceed it is never sent.
    context: u64,
    timeout: Duration,
    #[cfg(feature = "test-support")]
    probe_timeout: Duration,
    limits: IntentLimits,
    page: PageSubjectSettings,
    steer: SteerSettings,
    http: reqwest::Client,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    stream: bool,
    think: bool,
    format: &'a serde_json::Value,
    options: ChatOptions,
}

#[derive(Serialize)]
struct ChatOptions {
    temperature: f64,
    /// Every question of EVY's asks for the same: a model that is loaded with another is loaded again, or
    /// keeps it.
    num_ctx: u64,
    num_predict: u64,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
}

/// The parts of a `/api/chat` reply extraction reads.
#[derive(Deserialize)]
struct ChatReply {
    message: ReplyMessage,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

impl ChatReply {
    /// Tokens of the prompt and the reply: the context's size or more means it was cut short.
    fn used(&self) -> u64 {
        self.prompt_eval_count.unwrap_or_default() + self.eval_count.unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: String,
}

#[cfg(feature = "test-support")]
#[derive(Deserialize)]
struct VersionReply {
    version: String,
}

#[cfg(feature = "test-support")]
#[derive(Serialize)]
struct ShowRequest<'a> {
    model: &'a str,
}

#[cfg(feature = "test-support")]
#[derive(Deserialize)]
struct ShowReply {
    /// The least Ollama version the model runs on.
    #[serde(default)]
    requires: Option<String>,
}

impl OllamaExtractor {
    pub(crate) fn new(settings: &Settings) -> OllamaExtractor {
        let model = settings.model();
        OllamaExtractor::with(
            model.ollama().clone(),
            (model.id(), model.ollama_context()),
            settings.engine(),
            model.timing(),
        )
    }

    /// The client uses no proxy and follows no redirect, so a request reaches the configured origin
    /// and nothing else.
    fn with(
        origin: OllamaOrigin,
        (model, context): (&str, u64),
        engine: &EngineSettings,
        timing: ModelTiming,
    ) -> OllamaExtractor {
        let http = reqwest::Client::builder()
            .connect_timeout(timing.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("reqwest client");
        OllamaExtractor {
            origin,
            model: model.to_owned(),
            context,
            timeout: engine.intent.timeout,
            #[cfg(feature = "test-support")]
            probe_timeout: timing.request_timeout,
            limits: engine.intent.limits,
            page: engine.page_subject.clone(),
            steer: engine.steer.clone(),
            http,
        }
    }

    /// Only an origin EVY manages, whose host is a loopback address, is ever contacted.
    /// The owner's text never leaves the machine.
    fn verified_loopback(&self) -> bool {
        let loopback = match self.origin.url().host() {
            Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
            Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
            _ => false,
        };
        loopback && self.origin.management() == OllamaManagement::Local
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin.base())
    }

    /// Whether the model is installed and runnable, from `/api/version`, `/api/tags` and
    /// `/api/show`. Never loads or pulls anything.
    #[cfg(feature = "test-support")]
    pub(crate) async fn probe(&self) -> Probe {
        let mut probe = Probe {
            failure: None,
            version: None,
            digest: None,
        };
        if !self.verified_loopback() {
            probe.failure = Some(Failure::NotLoopback);
            return probe;
        }
        let paths = &OLLAMA.paths;
        let Ok(version) = self.get::<VersionReply>(paths.version).await else {
            probe.failure = Some(Failure::Unreachable);
            return probe;
        };
        probe.version = Some(version.version.clone());
        let Ok(tags) = self.get::<TagsResponse>(paths.tags).await else {
            probe.failure = Some(Failure::Unreachable);
            return probe;
        };
        let Some(found) = tags.find(&self.model) else {
            probe.failure = Some(Failure::MissingWeights);
            return probe;
        };
        probe.digest = found.digest.clone();
        let shown = self
            .http
            .post(self.url(paths.show))
            .timeout(self.probe_timeout)
            .json(&ShowRequest { model: &self.model })
            .send()
            .await;
        probe.failure = match shown {
            Err(_) => Some(Failure::Unreachable),
            Ok(reply) if reply.status() == StatusCode::NOT_FOUND => Some(Failure::MissingWeights),
            Ok(reply) if !reply.status().is_success() => Some(Failure::Unsupported),
            Ok(reply) => match reply.json::<ShowReply>().await {
                Err(_) => Some(Failure::Unsupported),
                Ok(show) => (show.requires)
                    .is_some_and(|required| older(&version.version, &required))
                    .then_some(Failure::Unsupported),
            },
        };
        probe
    }

    #[cfg(feature = "test-support")]
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(self
            .http
            .get(self.url(path))
            .timeout(self.probe_timeout)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Extract the owner's request. A message that cannot be sent whole is a failure
    /// ([`Failure::OversizedRequest`]) and is never shortened. Every piece of evidence in the reply must
    /// be the owner's own words. A failure is its reason code only.
    pub(crate) async fn run(&self, message: &str) -> Result<Candidates, Failure> {
        let chat = INTENT.chat();
        let request = self.request(&chat, user_turn(message), self.limits.max_request_bytes)?;
        let reply = self
            .chat(&request, self.timeout, self.limits.max_response_bytes)
            .await?;
        if reply.used() >= self.context {
            return Err(Failure::Truncated);
        }
        let candidates =
            Candidates::parse(&reply.message.content).map_err(|_invalid| Failure::InvalidReply)?;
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
        let bytes = (limits.max_request_bytes, limits.max_response_bytes);
        let named: PageSubjectReply =
            (self.ask(&PAGE_SUBJECT.chat(), user, bytes, self.page.timeout)).await?;
        if !PERMISSIONS.vocabulary.subjects().contains(&named.subject) {
            return Err(Failure::InvalidReply);
        }
        Ok(named.subject)
    }

    /// The model's reply to `user` under `chat`. A request or a reply over its size of `max_bytes`
    /// is a failure; neither is ever shortened.
    async fn ask<T: DeserializeOwned>(
        &self,
        chat: &Chat<'_>,
        user: String,
        max_bytes: (usize, usize),
        timeout: Duration,
    ) -> Result<T, Failure> {
        let (max_request, max_response) = max_bytes;
        let request = self.request(chat, user, max_request)?;
        let reply = self.chat(&request, timeout, max_response).await?;
        if reply.used() >= self.context {
            return Err(Failure::Truncated);
        }
        serde_json::from_str(&reply.message.content).map_err(|_invalid| Failure::InvalidReply)
    }

    /// A fresh, tool-free chat: `chat`'s system prompt, then `user`. [`Failure::OversizedRequest`]
    /// when it is over `max_bytes` or, with room for the reply, the model's context (a token is never
    /// shorter than a byte): nothing is sent. Nothing is built for an origin that is not EVY's
    /// own loopback.
    fn request<'a>(
        &'a self,
        chat: &Chat<'a>,
        user: String,
        max_bytes: usize,
    ) -> Result<ChatRequest<'a>, Failure> {
        if !self.verified_loopback() {
            return Err(Failure::NotLoopback);
        }
        let request = ChatRequest {
            model: &self.model,
            messages: [
                ChatMessage {
                    role: &chat.roles.system,
                    content: chat.system.join("\n"),
                },
                ChatMessage {
                    role: &chat.roles.user,
                    content: user,
                },
            ],
            stream: chat.stream,
            think: chat.think,
            format: chat.schema,
            options: ChatOptions {
                temperature: chat.options.temperature,
                num_ctx: self.context,
                num_predict: chat.options.num_predict,
            },
        };
        // The exact bytes `json` sends.
        let bytes = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        let context = (self.context).saturating_sub(chat.options.num_predict);
        let fits = bytes <= max_bytes && u64::try_from(bytes).is_ok_and(|bytes| bytes <= context);
        fits.then_some(request).ok_or(Failure::OversizedRequest)
    }

    async fn chat(
        &self,
        request: &ChatRequest<'_>,
        timeout: Duration,
        limit: usize,
    ) -> Result<ChatReply, Failure> {
        let reply = tokio::time::timeout(timeout, self.send(request, limit))
            .await
            .map_err(|_elapsed| Failure::Timeout)??;
        serde_json::from_slice(&reply).map_err(|_invalid| Failure::InvalidReply)
    }

    async fn send(&self, request: &ChatRequest<'_>, limit: usize) -> Result<Vec<u8>, Failure> {
        let unreachable = |e: reqwest::Error| {
            if e.is_timeout() {
                Failure::Timeout
            } else {
                Failure::Unreachable
            }
        };
        let mut response = self
            .http
            .post(self.url(OLLAMA.paths.chat))
            .json(request)
            .send()
            .await
            .map_err(unreachable)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(Failure::MissingWeights);
        }
        if status.is_redirection() {
            return Err(Failure::Unreachable);
        }
        if !status.is_success() {
            return Err(Failure::Unsupported);
        }
        let declared = response
            .content_length()
            .and_then(|n| usize::try_from(n).ok());
        if declared.is_some_and(|n| n > limit) {
            return Err(Failure::OversizedReply);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if bytes.len() + chunk.len() > limit {
                return Err(Failure::OversizedReply);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

#[async_trait]
impl IntentExtractor for OllamaExtractor {
    async fn extract(&self, message: String) -> Result<Candidates, Failure> {
        self.run(&message).await
    }
}

#[async_trait]
impl PageNamer for OllamaExtractor {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        self.name_page(&page).await
    }
}

#[async_trait]
impl SteerReader for OllamaExtractor {
    async fn read(&self, question: SteerQuestion) -> SteerReading {
        let limits = &self.steer.limits;
        let bytes = (limits.max_request_bytes, limits.max_response_bytes);
        let user = STEER.user_turn(&question);
        (self
            .ask(&STEER.chat(), user, bytes, self.steer.timeout)
            .await)
            .map(|read: SteerReply| read.about)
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

/// Whether dotted version `running` is older than `required`. Unparseable versions are not
/// compared.
#[cfg(feature = "test-support")]
fn older(running: &str, required: &str) -> bool {
    let parts = |v: &str| {
        let core = v.split(['-', '+']).next().unwrap_or_default();
        core.split('.')
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
    };
    match (parts(running), parts(required)) {
        (Some(running), Some(required)) => running < required,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
