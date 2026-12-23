//! The model benchmark's entry point (`examples/model_benchmark`, re-exported as
//! `evy_host::intent_benchmark`): the real extractor and the host matcher over JSON, without
//! making the engine's types public. An operation is decided by the decision table alone, without
//! the classifier or the rules for a hook's check. Not for anything else.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;

use super::ollama::OllamaExtractor;
pub use super::ollama::{Failure, Probe};
use super::{Candidates, OwnerInput, PageQuestion};
use crate::config::Settings;
use crate::contracts::{INTENT, PAGE_SUBJECT, PERMISSIONS, wire_name};
use crate::engine::facts;
use crate::engine::policy::{Decision, Operation, Sensitivity, assess, decide, match_intent};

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
    let namer = OllamaExtractor::new(settings);
    let started = Instant::now();
    let subject = namer.name_page(&question).await;
    Ok(Naming {
        subject,
        elapsed: started.elapsed(),
    })
}

/// Whether reading a page of `subject` asks first: the decision table rates the resource
/// the subject stands for as protected. `None` for a word the namer never answers.
pub fn asks_to_read(subject: &str) -> Option<bool> {
    let nature = facts::TOOL_FACTS.browser.subjects.get(subject)?;
    let rule = PERMISSIONS.resources.get(nature)?;
    Some(rule.sensitivity > Sensitivity::None)
}

pub async fn probe(settings: &Settings) -> Probe {
    OllamaExtractor::new(settings).probe().await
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
    let input = owner_input(message);
    let extractor = OllamaExtractor::new(settings);
    let started = Instant::now();
    let result = extractor.run(&input).await;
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
    let input = owner_input(message);
    let candidates = Candidates::parse(&candidates.to_string())?;
    let op = Operation::new(
        id,
        serde_json::from_value(turn.clone()).context("turn")?,
        serde_json::from_value(facts.clone()).context("facts")?,
        parameters.clone(),
    )?;
    let coverage = match_intent(&candidates, &input, &op, &BTreeSet::new());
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

fn owner_input(message: &str) -> OwnerInput {
    OwnerInput {
        text: message.to_owned(),
    }
}
