//! Whether a model server answers and whether a model on it works, for any address and model: the
//! ones of EVY's settings and the ones an agent's profile names.

use std::time::Duration;

use evy_contracts::model_failure::{ModelFailure, ModelQuestion};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::{OLLAMA, fill};
use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::json;
use tokio::time::Instant;

use super::answers::{PsResponse, Refusal, TagsResponse, VersionResponse};
use super::http_client;
use crate::config::Settings;
use crate::config::defaults::MODEL;
use crate::text::clip;

/// A model as it is asked: a check of one says nothing of another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelTarget {
    /// The server's, without the path of any of its APIs.
    pub address: String,
    pub model: String,
    /// In tokens.
    pub context: u64,
}

/// Asks model servers. Never starts one, and changes nothing on it but which model is loaded.
#[derive(Clone, Debug)]
pub struct ModelChecks {
    http: reqwest::Client,
    /// For what a server answers without a model.
    short: Duration,
    /// For the first answer, which a cold model is loaded for.
    warm: Duration,
    /// For the plain question, once the model is loaded.
    answer_limit: Duration,
    /// How long an answer is waited for when its limit is over.
    ceiling: Duration,
}

/// The answer to `/api/chat`.
#[derive(Deserialize)]
struct Chat {
    message: Said,
}

#[derive(Deserialize)]
struct Said {
    content: String,
}

/// Why a request got no answer.
enum NoAnswer {
    Silent,
    /// It took the request, and sent nothing for as long as it had.
    Late,
    /// The server's own words, or its status when it gave none.
    Refused(String),
    /// What it sent is not what this path answers.
    OtherShape,
}

/// The most of a wrong answer that is shown, in bytes.
const SHOWN: usize = 80;

impl ModelChecks {
    pub fn new(settings: &Settings) -> ModelChecks {
        let model = settings.model();
        let timing = model.timing();
        let longest = timing.warm_timeout.max(timing.check_ceiling);
        ModelChecks {
            http: http_client(&timing, longest, model.use_proxy()),
            short: settings.timing().checks.server_answer,
            warm: timing.warm_timeout,
            answer_limit: settings.engine().page_subject.timeout,
            ceiling: timing.check_ceiling,
        }
    }

    /// The server at `address` says its version.
    pub async fn server(&self, address: &str) -> Result<(), ModelFailure> {
        let version: Result<VersionResponse, _> = self.get(address, OLLAMA.paths.version).await;
        version.map(drop).map_err(|e| e.of_server(address))
    }

    /// The server has the model. Loads nothing.
    pub async fn listed(&self, target: &ModelTarget) -> Result<(), ModelFailure> {
        self.digest(target).await.map(drop)
    }

    /// The digest of the model, which the server has.
    async fn digest(&self, target: &ModelTarget) -> Result<Option<String>, ModelFailure> {
        let address = &target.address;
        let tags: Result<TagsResponse, _> = self.get(address, OLLAMA.paths.tags).await;
        let tags = tags.map_err(|e| e.of_server(address))?;
        let found = tags.find(&target.model).map(|found| found.digest.clone());
        found.ok_or_else(|| ModelFailure::ModelMissing {
            address: address.clone(),
            model: target.model.clone(),
        })
    }

    /// Every model of the server at `address`. Loads nothing.
    pub async fn models(&self, address: &str) -> Result<Vec<String>, ModelFailure> {
        let tags: Result<TagsResponse, _> = self.get(address, OLLAMA.paths.tags).await;
        tags.map(TagsResponse::names)
            .map_err(|e| e.of_server(address))
    }

    /// The model is loaded with its context, and answers a plain question in time. The caller bounds the
    /// whole check.
    pub async fn answers(&self, target: &ModelTarget) -> Result<(), ModelFailure> {
        let digest = self.digest(target).await?;
        self.warm_up(target).await?;
        self.has_its_context(target, digest.as_deref()).await?;
        let ask = || self.ask_plainly(target);
        self.in_time(ModelQuestion::Plain, self.answer_limit, ask)
            .await
    }

    /// Asks the way an agent does, with no context: how the model is loaded then is what the agents get.
    async fn warm_up(&self, target: &ModelTarget) -> Result<(), ModelFailure> {
        let path = format!("{}{}", MODEL.runtime_api_path, OLLAMA.paths.completions);
        let ask = json!({
            "model": target.model,
            "messages": [{ "role": "user", "content": MODEL.plain_question.ask }],
            "stream": false,
            "reasoning_effort": MODEL.model.reasoning_effort,
        });
        let warmed: Result<IgnoredAny, _> = self.post(target, &path, &ask, self.warm).await;
        warmed.map(drop).map_err(|e| match e {
            NoAnswer::Silent => e.of_server(&target.address),
            e => ModelFailure::NotLoaded {
                why: e.words(&target.address, self.warm),
            },
        })
    }

    async fn has_its_context(
        &self,
        target: &ModelTarget,
        digest: Option<&str>,
    ) -> Result<(), ModelFailure> {
        let loaded: Result<PsResponse, _> = self.get(&target.address, OLLAMA.paths.ps).await;
        let loaded = loaded.map_err(|e| e.of_server(&target.address))?;
        let context = loaded.status_of(&target.model, digest).context_length;
        match context {
            Some(got) if got >= target.context => Ok(()),
            Some(got) => Err(ModelFailure::ContextTooSmall {
                got,
                want: target.context,
            }),
            None => Err(ModelFailure::NotLoaded {
                why: REPAIR_TEXT.reasons.no_context.clone(),
            }),
        }
    }

    async fn ask_plainly(&self, target: &ModelTarget) -> Result<(), ModelFailure> {
        let question = &MODEL.plain_question;
        let ask = json!({
            "model": target.model,
            "messages": [{ "role": "user", "content": question.ask }],
            "stream": false,
            "think": false,
            "options": { "num_ctx": target.context, "temperature": 0 },
        });
        let chat: Result<Chat, _> =
            (self.post(target, OLLAMA.paths.chat, &ask, self.ceiling)).await;
        let wrong = |why| ModelFailure::WrongAnswer {
            to: ModelQuestion::Plain,
            why,
        };
        let chat = chat.map_err(|e| match e {
            NoAnswer::Silent => e.of_server(&target.address),
            e => wrong(e.words(&target.address, self.ceiling)),
        })?;
        let said = chat.message.content.trim();
        if said.trim_end_matches('.') != question.answer {
            let said = clip(said, SHOWN);
            return Err(wrong(fill(&REPAIR_TEXT.reasons.said, &[("said", &said)])));
        }
        Ok(())
    }

    /// The question `to` a model, as `ask` puts it, is answered within `limit`. A late answer is waited
    /// for up to the ceiling, and the question is asked once more.
    pub async fn in_time<F>(
        &self,
        to: ModelQuestion,
        limit: Duration,
        ask: impl Fn() -> F,
    ) -> Result<(), ModelFailure>
    where
        F: Future<Output = Result<(), ModelFailure>>,
    {
        let timed = async || {
            let asked = Instant::now();
            let answered = tokio::time::timeout(self.ceiling, ask()).await;
            answered.map_err(|_elapsed| ModelFailure::WrongAnswer {
                to,
                why: no_answer(self.ceiling),
            })??;
            Ok(asked.elapsed())
        };
        if timed().await? <= limit {
            return Ok(());
        }
        let took = timed().await?;
        if took <= limit {
            return Ok(());
        }
        Err(ModelFailure::TooSlow { to, took, limit })
    }

    async fn get<T: DeserializeOwned>(&self, address: &str, path: &str) -> Result<T, NoAnswer> {
        let request = self.http.get(format!("{address}{path}"));
        answer(request.timeout(self.short)).await
    }

    async fn post<T: DeserializeOwned>(
        &self,
        target: &ModelTarget,
        path: &str,
        body: &serde_json::Value,
        limit: Duration,
    ) -> Result<T, NoAnswer> {
        let request = self.http.post(format!("{}{path}", target.address));
        answer(request.json(body).timeout(limit)).await
    }
}

/// A model said nothing for as long as EVY waits.
pub(crate) fn no_answer(limit: Duration) -> String {
    let limit = limit.as_secs().to_string();
    fill(&REPAIR_TEXT.reasons.no_answer, &[("limit", &limit)])
}

impl NoAnswer {
    /// To what a server answers without a model.
    fn of_server(&self, address: &str) -> ModelFailure {
        match self {
            NoAnswer::Silent => ModelFailure::silent(address),
            NoAnswer::Late => ModelFailure::ServerUnreachable {
                why: REPAIR_TEXT.reasons.late.clone(),
            },
            NoAnswer::Refused(_) | NoAnswer::OtherShape => ModelFailure::ServerUnreachable {
                why: self.words(address, Duration::ZERO),
            },
        }
    }

    /// `limit`: how long it had.
    fn words(&self, address: &str, limit: Duration) -> String {
        let texts = &REPAIR_TEXT.reasons;
        match self {
            NoAnswer::Silent => fill(&texts.silent, &[("address", address)]),
            NoAnswer::Late => no_answer(limit),
            NoAnswer::Refused(error) => fill(&texts.refused, &[("error", error)]),
            NoAnswer::OtherShape => texts.wrong_shape.clone(),
        }
    }
}

async fn answer<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, NoAnswer> {
    let silent = |e: reqwest::Error| {
        if e.is_timeout() && !e.is_connect() {
            NoAnswer::Late
        } else {
            NoAnswer::Silent
        }
    };
    let response = request.send().await.map_err(silent)?;
    let status = response.status();
    let body = response.bytes().await.map_err(silent)?;
    if status != StatusCode::OK {
        let said = serde_json::from_slice::<Refusal>(&body).map(|refusal| refusal.error);
        return Err(NoAnswer::Refused(
            said.unwrap_or_else(|_| status.to_string()),
        ));
    }
    serde_json::from_slice(&body).map_err(|_other_shape| NoAnswer::OtherShape)
}
