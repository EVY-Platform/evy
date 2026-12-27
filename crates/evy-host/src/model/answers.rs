//! The answers of `/api/version`, `/api/tags`, `/api/ps` and `/api/pull` (checked against Ollama
//! 0.40.21).

use evy_contracts::OLLAMA;
use serde::Deserialize;

/// `qwen3.5` and `qwen3.5:latest` name the same model; tags compare exactly otherwise.
pub(crate) fn same_model(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let last = s.rsplit('/').next().unwrap_or(s);
        if last.contains(':') {
            s.to_string()
        } else {
            format!("{s}:{}", OLLAMA.implicit_tag)
        }
    }
    norm(a) == norm(b)
}

#[derive(Deserialize)]
pub(super) struct VersionResponse {
    pub(super) version: String,
}

/// What Ollama says when it refuses.
#[derive(Deserialize)]
pub(super) struct Refusal {
    pub(super) error: String,
}

/// `GET /api/tags`. Also read by local intent extraction to find its own model.
#[derive(Deserialize, Default)]
pub(crate) struct TagsResponse {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
pub(crate) struct TagModel {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    pub(crate) digest: Option<String>,
    #[serde(default)]
    pub(super) details: Option<TagDetails>,
}

#[derive(Deserialize)]
pub(super) struct TagDetails {
    #[serde(default)]
    pub(super) runner: Option<String>,
}

impl TagsResponse {
    pub(super) fn names(self) -> Vec<String> {
        self.models.into_iter().map(|model| model.name).collect()
    }

    pub(crate) fn find(&self, model: &str) -> Option<&TagModel> {
        self.models
            .iter()
            .find(|m| same_model(&m.name, model) || same_model(&m.model, model))
    }
}

#[derive(Deserialize, Default)]
pub(super) struct PsResponse {
    #[serde(default)]
    models: Vec<PsModel>,
}

#[derive(Deserialize)]
struct PsModel {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    runner: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Default)]
pub(super) struct PsStatus {
    pub(super) loaded: bool,
    pub(super) runner: Option<String>,
    pub(super) context_length: Option<u64>,
}

impl PsResponse {
    /// Ollama loads two models of one digest once, and lists it under the name it was first called by.
    pub(super) fn status_of(&self, model: &str, digest: Option<&str>) -> PsStatus {
        let named = |m: &&PsModel| same_model(&m.name, model) || same_model(&m.model, model);
        let same = |m: &&PsModel| digest.is_some() && m.digest.as_deref() == digest;
        (self.models.iter().find(named))
            .or_else(|| self.models.iter().find(same))
            .map_or_default(|m| PsStatus {
                loaded: true,
                runner: m.runner.clone(),
                context_length: m.context_length,
            })
    }
}

/// `POST /api/show`: only what a model's own settings are, one `name value` a line.
#[derive(Deserialize)]
pub(super) struct ShowResponse {
    #[serde(default)]
    parameters: String,
}

impl ShowResponse {
    /// The context the model is loaded with when a call asks for none.
    pub(super) fn context(&self) -> Option<u64> {
        self.parameters.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("num_ctx")).then(|| words.next()?.parse().ok())?
        })
    }
}

/// One line of `POST /api/pull`, which answers 200 and streams NDJSON, errors included:
///
/// ```text
/// {"status":"pulling manifest"}
/// {"status":"pulling <digest>","digest":"sha256:…","total":N,"completed":M}
/// {"status":"success"}           or, still with HTTP 200:   {"error":"…"}
/// ```
#[derive(Deserialize)]
pub(super) struct PullProgress {
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) completed: Option<u64>,
    #[serde(default)]
    pub(super) total: Option<u64>,
    #[serde(default)]
    pub(super) error: Option<String>,
}
