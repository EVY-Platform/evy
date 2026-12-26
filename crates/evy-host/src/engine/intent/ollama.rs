//! The local model as it answers the host's questions ([`super::reader`]), each one tool-free call to
//! Ollama's native chat endpoint.
//!
//! It is the agent's model for this platform (`settings.model().id()`), so nothing is downloaded
//! or loaded twice. The model manager pulls it, this never does: with the model missing a call
//! fails as [`Failure::MissingWeights`]. Only an Ollama on this computer is asked.

use std::net::IpAddr;
use std::time::Duration;

use anyhow::Result;
use evy_contracts::OLLAMA;
use reqwest::StatusCode;
#[cfg(feature = "test-support")]
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use url::Host;

use super::Failure;
use super::contract::{Chat, IntentOptions};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::{ModelTiming, Settings};
#[cfg(feature = "test-support")]
use crate::model::answers::TagsResponse;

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

/// What a question and its answer may be at most.
#[derive(Clone, Copy)]
pub(super) struct MaxBytes {
    pub request: usize,
    pub response: usize,
}

pub(crate) struct OllamaAnswers {
    origin: OllamaOrigin,
    model: String,
    #[cfg(feature = "test-support")]
    probe_timeout: Duration,
    http: reqwest::Client,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    stream: bool,
    think: bool,
    format: &'a serde_json::Value,
    options: &'a IntentOptions,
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

impl OllamaAnswers {
    pub(crate) fn new(settings: &Settings) -> OllamaAnswers {
        let model = settings.model();
        OllamaAnswers::with(model.ollama().clone(), model.id(), model.timing())
    }

    /// The client uses no proxy and follows no redirect, so a request reaches the configured origin
    /// and nothing else.
    pub(super) fn with(origin: OllamaOrigin, model: &str, timing: ModelTiming) -> OllamaAnswers {
        let http = reqwest::Client::builder()
            .connect_timeout(timing.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("reqwest client");
        OllamaAnswers {
            origin,
            model: model.to_owned(),
            #[cfg(feature = "test-support")]
            probe_timeout: timing.request_timeout,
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

    /// The model's reply to `user` under `chat`, as JSON text. A request or a reply over its size of
    /// `max_bytes` is a failure; neither is ever shortened.
    pub(super) async fn answer(
        &self,
        chat: &Chat<'_>,
        user: String,
        max_bytes: MaxBytes,
        timeout: Duration,
    ) -> Result<String, Failure> {
        let request = self.request(chat, user, max_bytes.request)?;
        let reply = self.chat(&request, timeout, max_bytes.response).await?;
        if reply.used() >= chat.options.num_ctx {
            return Err(Failure::Truncated);
        }
        Ok(reply.message.content)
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
            options: chat.options,
        };
        // The exact bytes `json` sends.
        let bytes = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        let context = (chat.options.num_ctx).saturating_sub(chat.options.num_predict);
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
