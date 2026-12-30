//! The two systems, each from a step's text to its labels: Qwen reading the step into the
//! classifier's inputs for the `CatBoost` heads to score, and Laya answering for itself.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use evy_contracts::OLLAMA;
use evy_host::config::Settings;
use evy_host::engine::{MeasuredClassifier, fetched_library_dir};
use evy_host::intent_benchmark::name_page;
use serde::Deserialize;
use serde_json::{Value, json};

use super::cases::{Case, Kind, Labels, PROMPTS, Thresholds};
use super::inputs::{UNKNOWN, reply_schema, vector};
use super::score::{Probabilities, choose};

/// What a system said of one step.
#[derive(Default)]
pub(crate) struct Answer {
    /// The labels, once for each of the system's [`System::readings`].
    pub labels: Vec<Labels>,
    /// From sending the request to the labels.
    pub elapsed: Duration,
    /// Of `elapsed`, what the `CatBoost` heads took.
    pub scoring: Duration,
    /// Qwen's inputs, or its whole reply when it could not be used.
    pub detail: Value,
    /// Laya's.
    pub probabilities: Probabilities,
    /// The reply could not be used.
    pub failed: bool,
}

pub(crate) enum System {
    QwenCatboost(Box<QwenCatboost>),
    /// Qwen naming a site with the question EVY asks it today, without `CatBoost`.
    QwenAlone(Box<Settings>),
    /// One of Ollama's decision models.
    Laya(String),
}

impl System {
    pub(crate) fn name(&self) -> String {
        match self {
            System::QwenCatboost(system) => format!("{} + CatBoost", system.model),
            System::QwenAlone(_) => format!("{} alone, EVY's question", self.model()),
            System::Laya(model) => model.clone(),
        }
    }

    /// Its name for each way its answers on `kind` are read: two where it has thresholds.
    pub(crate) fn readings(&self, kind: Kind) -> Vec<String> {
        let name = self.name();
        match thresholds(self.model(), kind) {
            Some(_) => ["top answer", "fitted thresholds"]
                .map(|reading| format!("{name}, {reading}"))
                .into(),
            None => vec![name],
        }
    }

    pub(crate) fn model(&self) -> &str {
        match self {
            System::QwenCatboost(system) => &system.model,
            System::QwenAlone(settings) => settings.model().base(),
            System::Laya(model) => model,
        }
    }

    pub(crate) fn rates(&self, kind: Kind) -> bool {
        !matches!(self, System::QwenAlone(_)) || kind == Kind::Site
    }

    /// Whether its answers on `kind` have thresholds to fit.
    pub(crate) fn fits(&self, kind: Kind) -> bool {
        let flagged = |label: &String| PROMPTS.laya_flags.contains_key(label);
        matches!(self, System::Laya(_)) && PROMPTS.laya[&kind].keys().any(flagged)
    }

    pub(crate) async fn read(&self, ollama: &Ollama, case: &Case) -> Result<Answer> {
        match self {
            System::QwenCatboost(system) => system.read(ollama, case).await,
            System::QwenAlone(settings) => named(settings, case).await,
            System::Laya(model) => decided(model, ollama, case).await,
        }
    }
}

async fn named(settings: &Settings, case: &Case) -> Result<Answer> {
    let page = case.page.as_ref().context("only a site has a page")?;
    let naming = name_page(settings, &page.address, page.title.as_deref()).await?;
    let failed = naming.subject.is_err();
    let category = naming.subject.unwrap_or_else(|_| UNKNOWN.to_owned());
    Ok(Answer {
        labels: vec![Labels {
            category: Some(category),
            ..Labels::default()
        }],
        elapsed: naming.elapsed,
        failed,
        ..Answer::default()
    })
}

pub(crate) struct Ollama {
    base: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct Loaded {
    models: Vec<LoadedModel>,
}

#[derive(Deserialize)]
struct LoadedModel {
    name: String,
    size_vram: u64,
}

impl Ollama {
    pub(crate) fn new(settings: &Settings) -> Result<Ollama> {
        Ok(Ollama {
            base: settings.model().ollama().base(),
            http: (reqwest::Client::builder().no_proxy())
                .timeout(Duration::from_millis(PROMPTS.reply_limit_ms))
                .build()?,
        })
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let reply = (self.http.post(format!("{}{path}", self.base)))
            .json(body)
            .send()
            .await?;
        let status = reply.status();
        let text = reply.text().await?;
        ensure!(status.is_success(), "Ollama answered {status}: {text}");
        Ok(serde_json::from_str(&text)?)
    }

    pub(crate) async fn get(&self, path: &str) -> Result<Value> {
        let reply = self.http.get(format!("{}{path}", self.base)).send().await?;
        Ok(reply.error_for_status()?.json().await?)
    }

    /// Takes `model` out of memory, so that the next call is a cold start.
    pub(crate) async fn unload(&self, model: &str) -> Result<()> {
        let body = json!({ "model": model, "keep_alive": 0 });
        (self.post("/api/generate", &body).await)
            .with_context(|| format!("{model} was not unloaded"))?;
        Ok(())
    }

    /// The memory `model` has while it is loaded, in bytes.
    pub(crate) async fn memory(&self, model: &str) -> Result<u64> {
        let loaded: Loaded = serde_json::from_value(self.get(OLLAMA.paths.ps).await?)?;
        let found = loaded.models.into_iter().find(|m| m.name == model);
        Ok(found
            .with_context(|| format!("{model} is not loaded"))?
            .size_vram)
    }
}

pub(crate) struct QwenCatboost {
    model: String,
    context: u64,
    classifier: MeasuredClassifier,
}

impl QwenCatboost {
    /// The agent's own model, and the packaged heads in the program `evy-classifier`, built beside
    /// this one.
    pub(crate) async fn start(settings: &Settings) -> Result<QwenCatboost> {
        let here = std::env::current_exe()?;
        let folder = here.ancestors().nth(2).context("no build folder")?;
        let program = folder.join("evy-classifier");
        ensure!(
            program.exists(),
            "{} is missing: build it with the same profile (cargo build -p evy-host --bin evy-classifier)",
            program.display()
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let library = fetched_library_dir(&root, evy_test_support::environment::cargo_target_dir);
        let classifier = (MeasuredClassifier::start(program, &library).await)
            .context("scripts/fetch-classifier.sh fetches the library")?;
        Ok(QwenCatboost {
            model: settings.model().base().to_owned(),
            context: settings.model().ollama_context(),
            classifier,
        })
    }

    async fn read(&self, ollama: &Ollama, case: &Case) -> Result<Answer> {
        let prompt = &PROMPTS.qwen;
        let started = Instant::now();
        let reply = ollama
            .post(
                OLLAMA.paths.chat,
                &json!({
                    "model": self.model,
                    "messages": [
                        { "role": "system", "content": prompt.system.join("\n") },
                        { "role": "user", "content": case.text },
                    ],
                    "stream": false,
                    "think": false,
                    "format": reply_schema(),
                    "options": {
                        "temperature": 0,
                        "num_ctx": self.context,
                        "num_predict": prompt.num_predict,
                    },
                }),
            )
            .await?;
        let content = reply["message"]["content"].as_str().unwrap_or_default();
        let vector = vector(case.kind, content);
        let scoring = Instant::now();
        let labels = match &vector {
            Ok((_, vector)) => labels(&self.classifier.score(vector.clone()).await?)?,
            Err(_) => abstained(),
        };
        Ok(Answer {
            labels: vec![labels],
            elapsed: started.elapsed(),
            scoring: scoring.elapsed(),
            failed: vector.is_err(),
            detail: vector.map_or_else(|_| json!(content), |(inputs, _)| Value::Object(inputs)),
            ..Answer::default()
        })
    }
}

/// The heads' answers as labels. A head that abstained does not know.
fn labels(scored: &Value) -> Result<Labels> {
    let word = |head: &str, flagged: &str, clear: &str| -> Result<Option<String>> {
        Ok(Some(
            match scored[head].as_str() {
                Some("flag") => flagged,
                Some("clear") => clear,
                Some("abstain") => UNKNOWN,
                other => bail!("the {head} head answered {other:?}"),
            }
            .to_owned(),
        ))
    };
    let own = |head: &str| scored[head].as_str().map(str::to_owned);
    Ok(Labels {
        access: word("access", "sensitive", "ordinary")?,
        action: word("action", "consequential", "routine")?,
        risk: own("risk"),
        category: own("category").or_else(|| Some(UNKNOWN.to_owned())),
    })
}

/// The labels of a step that nothing is known about.
fn abstained() -> Labels {
    let unknown = Some(UNKNOWN.to_owned());
    Labels {
        access: unknown.clone(),
        action: unknown.clone(),
        risk: None,
        category: unknown,
    }
}

/// Those fitted to the answers of `model` on `kind`. Sites have none.
fn thresholds(model: &str, kind: Kind) -> Option<&'static Thresholds> {
    PROMPTS.laya_thresholds.get(model)?.get(&kind)
}

/// What the decision model `model` answers to every question about the step.
async fn decided(model: &str, ollama: &Ollama, case: &Case) -> Result<Answer> {
    let questions = &PROMPTS.laya[&case.kind];
    let started = Instant::now();
    let reply = ollama
        .post(
            "/v1/systemone",
            &json!({ "model": model, "state": case.text, "questions": questions }),
        )
        .await?;
    let elapsed = started.elapsed();
    let probabilities = questions
        .keys()
        .map(|label| {
            let answers = reply["answers"][label]["probabilities"].clone();
            let answers = serde_json::from_value(answers)
                .with_context(|| format!("{model} gave no answer on {label}"))?;
            Ok((label.clone(), answers))
        })
        .collect::<Result<Probabilities>>()?;
    let fitted = thresholds(model, case.kind).map(Some);
    Ok(Answer {
        labels: (std::iter::once(None).chain(fitted))
            .map(|thresholds| choose(&probabilities, thresholds))
            .collect(),
        elapsed,
        probabilities,
        ..Answer::default()
    })
}
