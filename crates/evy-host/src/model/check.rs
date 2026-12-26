//! Whether a model server answers and whether a model on it works, for any address and model: the
//! ones of EVY's settings and the ones an agent's profile names.

use std::time::Duration;

use evy_contracts::OLLAMA;
use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::time::Instant;

use super::answers::{TagsResponse, VersionResponse};
use super::http_client;
use crate::config::Settings;
use crate::config::defaults::MODEL;

/// A model as it is asked: a check of one says nothing of another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelTarget {
    /// The server's, without the path of any of its APIs.
    pub address: String,
    pub model: String,
    /// In tokens.
    pub context: u64,
}

/// Why a server or a model does not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelFault {
    Silent {
        address: String,
    },
    /// It took the question, and sent nothing for too long.
    Late,
    /// [`ModelFault::Late`], to what a server answers without a model.
    ServerLate,
    /// The server's own words, or its status when it gave none.
    Refused(String),
    NotListed {
        address: String,
        model: String,
    },
    WrongAnswer,
    /// The right answer, after the limit.
    TooSlow {
        took: Duration,
        limit: Duration,
    },
}

/// Asks model servers. Never starts one, and changes nothing on it but which model is loaded.
#[derive(Clone, Debug)]
pub struct ModelChecks {
    http: reqwest::Client,
    /// For what a server answers without a model.
    short: Duration,
    /// For the plain question, once the model is loaded.
    answer_limit: Duration,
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

/// The answer to `/api/generate` without a prompt.
#[derive(Deserialize)]
struct Loaded {
    done: bool,
}

/// What Ollama says when it refuses.
#[derive(Deserialize)]
struct Refusal {
    error: String,
}

impl ModelChecks {
    pub fn new(settings: &Settings) -> ModelChecks {
        let model = settings.model();
        ModelChecks {
            http: http_client(&model.timing(), model.use_proxy()),
            short: settings.timing().checks.server_answer,
            answer_limit: settings.engine().page_subject.timeout,
        }
    }

    /// The server at `address` says its version.
    pub async fn server(&self, address: &str) -> Result<(), ModelFault> {
        let _: VersionResponse = self.get(address, OLLAMA.paths.version).await?;
        Ok(())
    }

    /// The server has the model. Loads nothing.
    pub async fn listed(&self, target: &ModelTarget) -> Result<(), ModelFault> {
        let tags: TagsResponse = self.get(&target.address, OLLAMA.paths.tags).await?;
        let found = tags.find(&target.model).map(drop);
        found.ok_or_else(|| ModelFault::NotListed {
            address: target.address.clone(),
            model: target.model.clone(),
        })
    }

    /// The model answers a plain question in time. It is loaded first, however long that takes: the
    /// caller bounds the whole check.
    pub async fn answers(&self, target: &ModelTarget) -> Result<(), ModelFault> {
        self.listed(target).await?;
        let options = json!({ "num_ctx": target.context, "temperature": 0 });
        let load = json!({ "model": target.model, "stream": false, "options": options });
        let loaded: Loaded = (self.post(&target.address, OLLAMA.paths.generate, &load)).await?;
        if !loaded.done {
            return Err(ModelFault::WrongAnswer);
        }
        let question = &MODEL.plain_question;
        let ask = json!({
            "model": target.model,
            "messages": [{ "role": "user", "content": question.ask }],
            "stream": false,
            "think": false,
            "options": options,
        });
        let asked = Instant::now();
        let chat: Chat = (self.post(&target.address, OLLAMA.paths.chat, &ask)).await?;
        let took = asked.elapsed();
        if chat.message.content.trim().trim_end_matches('.') != question.answer {
            return Err(ModelFault::WrongAnswer);
        }
        let limit = self.answer_limit;
        if took > limit {
            return Err(ModelFault::TooSlow { took, limit });
        }
        Ok(())
    }

    async fn get<T: DeserializeOwned>(&self, address: &str, path: &str) -> Result<T, ModelFault> {
        let request = self.http.get(format!("{address}{path}"));
        let answered = answer(address, request.timeout(self.short)).await;
        answered.map_err(|fault| match fault {
            ModelFault::Late => ModelFault::ServerLate,
            fault => fault,
        })
    }

    async fn post<T: DeserializeOwned>(
        &self,
        address: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T, ModelFault> {
        let request = self.http.post(format!("{address}{path}"));
        answer(address, request.json(body)).await
    }
}

async fn answer<T: DeserializeOwned>(
    address: &str,
    request: reqwest::RequestBuilder,
) -> Result<T, ModelFault> {
    let silent = |e: reqwest::Error| {
        if e.is_timeout() && !e.is_connect() {
            return ModelFault::Late;
        }
        ModelFault::Silent {
            address: address.to_owned(),
        }
    };
    let response = request.send().await.map_err(silent)?;
    let status = response.status();
    let body = response.bytes().await.map_err(silent)?;
    if status != StatusCode::OK {
        let said = serde_json::from_slice::<Refusal>(&body).map(|refusal| refusal.error);
        return Err(ModelFault::Refused(
            said.unwrap_or_else(|_| status.to_string()),
        ));
    }
    serde_json::from_slice(&body).map_err(|_other_shape| ModelFault::WrongAnswer)
}
