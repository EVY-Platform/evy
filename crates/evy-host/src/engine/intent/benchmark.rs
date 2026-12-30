//! The entry point of the benchmarks (`examples/model_benchmark` and `examples/permission_comparison`,
//! re-exported as `evy_host::intent_benchmark`): the real extractor and the host matcher over JSON, without
//! making the engine's types public. An operation is decided by the decision table alone, without
//! the classifier or the rules for a hook's check. Not for anything else.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use anyhow::{Context as _, Result};
use evy_contracts::answers::Layer;
use evy_contracts::wire_name;
use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;

use super::ollama::OllamaAnswers;
pub use super::ollama::Probe;
use super::reader::ModelReader;
use super::steer::{STEER, SteerQuestion, SteerReader as _};
use super::{Candidates, PageQuestion};
use crate::config::Settings;
use crate::deps::environment::HostEnvironment;
use crate::engine::facts;
pub use crate::engine::intent::Failure;
use crate::engine::intent::contract::{INTENT, PAGE_SUBJECT};
use crate::engine::intent::coverage::match_intent;
use crate::engine::policy::table::{PERMISSIONS, Sensitivity};
use crate::engine::policy::{Decision, Operation, assess, decide};
use crate::model::claude::Claude;

/// The settings with the model itself: only a running host makes the copy of it that EVY calls.
fn without_copy(settings: &Settings) -> Settings {
    let base = settings.model().clone().without_copy();
    settings.clone().with_model(base)
}

/// The reader the host uses.
fn reader(settings: &Settings) -> ModelReader {
    let settings = without_copy(settings);
    let cwd = std::env::temp_dir();
    let claude = Claude::new(&settings, cwd, HostEnvironment::from_process());
    ModelReader::new(&settings, claude)
}

pub fn versions() -> (String, String) {
    (INTENT.prompt_version.clone(), INTENT.schema_version.clone())
}

pub fn page_versions() -> (String, String) {
    (
        PAGE_SUBJECT.prompt_version.clone(),
        PAGE_SUBJECT.schema_version.clone(),
    )
}

#[derive(Debug)]
pub struct Naming {
    pub subject: Result<String, Failure>,
    /// From sending the request to the checked reply.
    pub elapsed: Duration,
}

/// Ask the host's namer once what the page at `address` with `title` is about, exactly as a
/// browser step on a site not named yet does. Fails only when `address` is not a web page.
pub async fn name_page(settings: &Settings, address: &str, title: Option<&str>) -> Result<Naming> {
    let (_, address) = facts::page_question(address).context("the address is not a web page")?;
    let question = PageQuestion {
        address,
        title: title.map(str::to_owned),
    };
    let namer = reader(settings);
    let started = Instant::now();
    let subject = namer.name_page(&question).await;
    Ok(Naming {
        subject,
        elapsed: started.elapsed(),
    })
}

pub fn steer_versions() -> (String, String) {
    (STEER.prompt_version.clone(), STEER.schema_version.clone())
}

#[derive(Clone, Copy, Debug)]
pub struct SteerSample {
    /// `now`, `later` or `unsure`.
    pub about: &'static str,
    /// Why the model gave no answer.
    pub failure: Option<Failure>,
    /// From sending the request to the checked reply.
    pub elapsed: Duration,
}

/// Ask the host's steer reader once whether `message`, sent while EVY works on `task`, is about
/// that task.
pub async fn read_steer(settings: &Settings, task: &str, message: &str) -> SteerSample {
    let reader = reader(settings);
    let question = SteerQuestion {
        task: task.to_owned(),
        message: message.to_owned(),
    };
    let started = Instant::now();
    let reading = reader.read(question).await;
    SteerSample {
        about: reading.about.as_str(),
        failure: reading.failure,
        elapsed: started.elapsed(),
    }
}

/// Whether reading a page of `subject` asks first: the decision table rates the resource
/// the subject stands for as protected. `None` for a word the namer never answers.
pub fn asks_to_read(subject: &str) -> Option<bool> {
    let nature = facts::contract::TOOL_FACTS.browser.subjects.get(subject)?;
    let rule = PERMISSIONS.resources.get(nature)?;
    Some(rule.sensitivity > Sensitivity::None)
}

/// Whether the local model can run here. Claude, when it answers `layer`, is not asked: `None`.
pub async fn probe(settings: &Settings, layer: Layer) -> Option<Probe> {
    if settings.model().layers().is_claude(layer) {
        return None;
    }
    Some(OllamaAnswers::new(&without_copy(settings)).probe().await)
}

pub struct Extraction {
    pub candidates: Result<Value, Failure>,
    /// From sending the request to the parsed reply.
    pub elapsed: Duration,
}

/// The owner's words in the candidates stay out of logs.
impl fmt::Debug for Extraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extraction")
            .field("failure", &self.candidates.as_ref().err())
            .field("elapsed", &self.elapsed)
            .finish_non_exhaustive()
    }
}

/// Run the host's extractor once on `message`.
pub async fn extract(settings: &Settings, message: &str) -> Extraction {
    let extractor = reader(settings);
    let started = Instant::now();
    let result = extractor.run(message).await;
    let elapsed = started.elapsed();
    let candidates = result.map(|c| serde_json::to_value(c).expect("candidates serialize"));
    Extraction {
        candidates,
        elapsed,
    }
}

/// What the host makes of some candidates for one operation, with no saved grants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Verified {
    /// The kinds the owner's instruction covers, by wire name.
    pub covered: Vec<String>,
    pub mismatch: bool,
    pub prohibited: bool,
    /// The operation's assessed risk, when it can be rated.
    pub risk: Option<String>,
    /// `proceed`, `ask`, `pause` or `deny`.
    pub decision: String,
    /// The kinds asked about, in order, when the decision is `ask`.
    pub asks: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Decided {
    Proceed,
    Ask,
    Pause,
    Deny,
}

/// Match `candidates` (the extractor's JSON) for the owner's `message` against the operation with verified `facts` and `parameters` in `turn` (JSON in the
/// engine's shapes), and decide it.
pub fn verify(
    candidates: &Value,
    message: &str,
    turn: &Value,
    id: &str,
    facts: &Value,
    parameters: &Value,
) -> Result<Verified> {
    let candidates = Candidates::parse(&candidates.to_string())?;
    let op = Operation::new(
        id,
        serde_json::from_value(turn.clone()).context("turn")?,
        serde_json::from_value(facts.clone()).context("facts")?,
        parameters.clone(),
    )?;
    let coverage = match_intent(&candidates, message, &op, &BTreeSet::new());
    let assessment = assess(&op);
    let decision = decide(&op, &assessment, &coverage, &[]).decision;
    let (decided, asks) = match &decision {
        Decision::Proceed => (Decided::Proceed, Vec::new()),
        Decision::Pause(_) => (Decided::Pause, Vec::new()),
        Decision::Deny(_) => (Decided::Deny, Vec::new()),
        Decision::Ask(checks) => (
            Decided::Ask,
            checks.iter().map(|c| c.kind.as_str().to_owned()).collect(),
        ),
    };
    Ok(Verified {
        covered: coverage
            .kinds
            .iter()
            .map(|k| k.as_str().to_owned())
            .collect(),
        mismatch: coverage.mismatch,
        prohibited: coverage.prohibited,
        risk: assessment.risk.as_ref().map(wire_name),
        decision: wire_name(&decided),
        asks,
    })
}
