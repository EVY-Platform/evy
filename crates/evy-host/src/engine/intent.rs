//! Owner intent: what the authenticated owner asked for in the current turn, as candidates a
//! local extractor proposes and the host then verifies.
//!
//! This module is the interface only. An [`IntentExtractor`] turns one [`OwnerInput`] (the
//! owner's message plus the trusted selections needed to resolve its references) into
//! [`Candidates`]. Nothing here grants anything: a candidate is a hint that
//! [`super::policy::match_intent`] compares with the verified facts of one operation. The
//! candidates are parsed strictly (no extra fields, no unsupported kinds) and every quoted piece
//! of evidence must occur in the owner's own text, outside anything the owner merely quoted.
//!
//! A missing, failed or late extraction supplies no candidates, and so no coverage: the ordinary
//! permission rules then decide ([`Unavailable`] is that case as an extractor). The real
//! extractor is [`ollama::OllamaExtractor`]: one tool-free call to a local Ollama per turn.
//!
//! [`benchmark`] is the narrow public entry point the intent benchmark (`tests/live_intent.rs`)
//! uses to run that extractor and the host matcher over fictional cases.

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::policy::{Kind, Terms};
use crate::contracts::PERMISSIONS;

pub(crate) mod ollama;

/// What the extractor is given: authenticated owner text and trusted selection context. Never
/// runtime summaries, web content, synced history or anything a model wrote.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerInput {
    /// The owner's current message.
    pub text: String,
    /// What the owner has selected, as the host verified it.
    pub selections: Vec<Selection>,
}

/// Something the owner selected (an offer, an account, a document), with the facts the host
/// verified for it. A selection is how a reference such as "it" or "this plan" is tied to exact
/// terms.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    /// The name shown to the owner.
    pub label: String,
    /// Verified host of the service.
    pub domain: Option<String>,
    /// Canonical identity of the exact resource, when the selection is that specific.
    pub document: Option<String>,
    pub account: Option<String>,
    /// The exact payment terms of a selected offer.
    pub terms: Option<Terms>,
}

/// The extractor's proposal for one owner turn. Zero or many requests are both valid.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidates {
    /// Requests the owner took back later in the same message, in their words. The extractor
    /// writes them first, so that it sets them apart before listing requests. They grant and
    /// forbid nothing.
    #[serde(default)]
    pub withdrawn: Vec<String>,
    pub requests: Vec<Candidate>,
    pub constraints: Vec<Constraint>,
    pub exclusions: Vec<Exclusion>,
    /// Choices the owner left open (a plan, a price), in the extractor's words.
    pub unresolved: Vec<String>,
}

/// One thing the owner may have asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub kind: Kind,
    /// The owner's verb, such as `open` or `subscribe`.
    pub operation: String,
    pub target: String,
    /// The owner's words this is based on.
    pub evidence: String,
}

/// A limit the owner put on the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Constraint {
    pub term: Term,
    pub value: String,
    pub evidence: String,
}

/// What a [`Constraint`] limits. `Other` is a condition the host cannot check, which therefore
/// covers nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Term {
    /// The most the owner agreed to pay, as a plain decimal.
    AmountLimit,
    Currency,
    Recurrence,
    Other,
}

impl Term {
    pub(crate) const ALL: [Term; 4] = [
        Term::AmountLimit,
        Term::Currency,
        Term::Recurrence,
        Term::Other,
    ];
}

/// Something the owner said not to do, including a correction of an earlier request and an
/// effect the owner says they will see to themselves ("I'll send it myself").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exclusion {
    pub operation: String,
    /// Empty when the owner named only the effect ("don't subscribe").
    pub target: String,
    pub evidence: String,
}

impl Candidates {
    /// Parse an extractor reply: extra fields and unsupported kinds or terms are refused.
    pub(crate) fn parse(json: &str) -> Result<Candidates> {
        serde_json::from_str(json).context("the intent candidates are not in the agreed shape")
    }

    /// Every piece of evidence must be the owner's own words: present in the authenticated
    /// text, and not only inside something the owner quoted.
    pub(crate) fn validate(&self, input: &OwnerInput) -> Result<()> {
        let quoted = quoted_spans(&input.text);
        let evidence = (self.requests.iter().map(|r| &r.evidence))
            .chain(self.constraints.iter().map(|c| &c.evidence))
            .chain(self.exclusions.iter().map(|e| &e.evidence));
        for quote in evidence {
            let quote = quote.trim();
            ensure!(!quote.is_empty(), "a candidate has no evidence");
            if !said_by_owner(&input.text, quote, &quoted) {
                // The evidence itself is turn-local owner text: never echo it.
                bail!("a candidate's evidence is not in the owner's own words");
            }
        }
        Ok(())
    }
}

/// Whether `quote` occurs in `text` outside every quoted span. Every occurrence counts, so a
/// phrase that is only quoted once can still be the owner's own words later in the text.
fn said_by_owner(text: &str, quote: &str, quoted: &[(usize, usize)]) -> bool {
    text.match_indices(quote).any(|(start, found)| {
        // Quotation delimiters, whitespace and punctuation cannot establish authorship.
        found.char_indices().any(|(offset, c)| {
            c.is_alphanumeric()
                && !quoted
                    .iter()
                    .any(|&(open, close)| (open..close).contains(&(start + offset)))
        })
    })
}

/// Byte ranges inside the quotation marks (or to the end of the text
/// when it is never closed), for the quotation marks in the contract.
fn quoted_spans(text: &str) -> Vec<(usize, usize)> {
    let pairs = &PERMISSIONS.intent.quotes;
    let mut spans = Vec::new();
    let mut open: Option<(usize, char)> = None;
    for (index, c) in text.char_indices() {
        match open {
            Some((start, close)) if c == close => {
                spans.push((start, index));
                open = None;
            }
            Some(_) => {}
            None => {
                open = pairs
                    .iter()
                    .find(|(opening, _)| *opening == c)
                    .map(|(_, close)| (index + c.len_utf8(), *close));
            }
        }
    }
    if let Some((start, _)) = open {
        spans.push((start, text.len()));
    }
    spans
}

/// Proposes what the owner asked for. Runs once per authenticated interactive owner turn, off
/// the engine loop; neither runtime can supply or change its result.
#[async_trait]
pub(crate) trait IntentExtractor: Send + Sync {
    async fn extract(&self, input: OwnerInput) -> Result<Candidates, ollama::Failure>;
}

/// No local extractor: every turn gets no candidates, so nothing is covered by inference.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Unavailable;

#[async_trait]
impl IntentExtractor for Unavailable {
    async fn extract(&self, _input: OwnerInput) -> Result<Candidates, ollama::Failure> {
        Ok(Candidates::default())
    }
}

/// A web page whose subject EVY asks the local model for: its address (without query or
/// fragment) and, when EVY knows it, its title. Neither is ever logged.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PageQuestion {
    pub address: String,
    pub title: Option<String>,
}

/// The address and title stay out of logs.
impl std::fmt::Debug for PageQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageQuestion").finish_non_exhaustive()
    }
}

/// Names what a web page is about, once per site, off the engine loop. The answer is a word of
/// `config/contracts/page-subject.json`'s schema; the decision table, not the model, decides
/// what that means. Never an input to the classifier.
#[async_trait]
pub(crate) trait PageNamer: Send + Sync {
    async fn name(&self, page: PageQuestion) -> Result<String, ollama::Failure>;
}

#[async_trait]
impl PageNamer for Unavailable {
    async fn name(&self, _page: PageQuestion) -> Result<String, ollama::Failure> {
        Err(ollama::Failure::Unreachable)
    }
}

/// The intent benchmark's entry point (`tests/live_intent.rs`, re-exported as
/// `evy_host::intent_benchmark`): the real extractor and the host matcher over JSON, so the
/// benchmark measures exactly what the host runs without making the engine's types public. Not
/// for anything else.
pub mod benchmark {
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

    /// The prompt and schema versions every result is recorded with.
    pub fn versions() -> (String, String) {
        (INTENT.prompt_version.clone(), INTENT.schema_version.clone())
    }

    /// The page subject prompt and schema versions.
    pub fn page_versions() -> (String, String) {
        (
            PAGE_SUBJECT.prompt_version.clone(),
            PAGE_SUBJECT.schema_version.clone(),
        )
    }

    /// One naming of a page's subject.
    #[derive(Debug)]
    pub struct Naming {
        /// The subject word, or why there is none.
        pub subject: Result<String, Failure>,
        /// From sending the request to the checked reply.
        pub elapsed: Duration,
    }

    /// Ask the host's namer once what the page at `address` with `title` is about, exactly as a
    /// browser step on a site not named yet does. Fails only when `address` is not a web page.
    pub async fn name_page(
        settings: &Settings,
        address: &str,
        title: Option<&str>,
    ) -> Result<Naming> {
        let (_, address) =
            facts::page_question(address).context("the address is not a web page")?;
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

    /// Whether the agent's model is installed and runnable on the host's Ollama.
    pub async fn probe(settings: &Settings) -> Probe {
        OllamaExtractor::new(settings).probe().await
    }

    /// One extraction.
    pub struct Extraction {
        /// The validated candidates, as JSON, or why there are none.
        pub candidates: Result<Value, Failure>,
        /// The model's reply text when it arrived and was rejected, for the benchmark's opt-in
        /// debug capture. `None` for accepted replies and for calls that got no reply.
        pub rejected_reply: Option<String>,
        /// From sending the request to the parsed reply.
        pub elapsed: Duration,
    }

    /// The owner's words in the candidates and the model's reply stay out of logs.
    impl fmt::Debug for Extraction {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Extraction")
                .field("failure", &self.candidates.as_ref().err())
                .field(
                    "rejected_reply_bytes",
                    &self.rejected_reply.as_ref().map(String::len),
                )
                .field("elapsed", &self.elapsed)
                .finish_non_exhaustive()
        }
    }

    /// Run the host's extractor once on `message` with `selections` (a JSON list of trusted
    /// selections). Fails only when the selections are malformed.
    pub async fn extract(
        settings: &Settings,
        message: &str,
        selections: &Value,
    ) -> Result<Extraction> {
        let input = owner_input(message, selections)?;
        let extractor = OllamaExtractor::new(settings);
        let started = Instant::now();
        let (result, reply) = extractor.run_keeping_reply(&input).await;
        let elapsed = started.elapsed();
        let rejected_reply = reply.filter(|_| result.is_err());
        let candidates = result.map(|c| serde_json::to_value(c).expect("candidates serialize"));
        Ok(Extraction {
            candidates,
            rejected_reply,
            elapsed,
        })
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

    /// Match `candidates` (the extractor's JSON) for the owner's `message` and `selections`
    /// against the operation with verified `facts` and `parameters` in `turn` (JSON in the
    /// engine's shapes), and decide it.
    pub fn verify(
        candidates: &Value,
        message: &str,
        selections: &Value,
        turn: &Value,
        id: &str,
        facts: &Value,
        parameters: &Value,
    ) -> Result<Verified> {
        let input = owner_input(message, selections)?;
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

    fn owner_input(message: &str, selections: &Value) -> Result<OwnerInput> {
        Ok(OwnerInput {
            text: message.to_owned(),
            selections: serde_json::from_value(selections.clone()).context("selections")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// The `intent` section of `config/fixtures/host/permissions.json` that this module reads.
    #[derive(Deserialize)]
    struct Fixture {
        intent: Cases,
    }

    #[derive(Deserialize)]
    struct Cases {
        example: Example,
        malformed: Vec<Malformed>,
        evidence: Vec<EvidenceCase>,
    }

    /// The worked example of the approvals plan.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Example {
        text: String,
        reply: serde_json::Value,
        requests: Vec<(Kind, String, String)>,
        unresolved: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Malformed {
        why: String,
        reply: serde_json::Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EvidenceCase {
        why: String,
        text: String,
        reply: serde_json::Value,
        accepted: bool,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/permissions.json"
        ))
        .unwrap()
    });

    fn input(text: &str) -> OwnerInput {
        OwnerInput {
            text: text.to_owned(),
            selections: Vec::new(),
        }
    }

    #[test]
    fn intent_example_reply_parses_into_typed_candidates() {
        let example = &FX.intent.example;
        let candidates = Candidates::parse(&example.reply.to_string()).unwrap();
        let requests: Vec<_> = candidates
            .requests
            .iter()
            .map(|r| (r.kind, r.operation.clone(), r.target.clone()))
            .collect();
        assert_eq!(requests, example.requests);
        assert_eq!(candidates.unresolved, example.unresolved);
        assert!(candidates.constraints.is_empty() && candidates.exclusions.is_empty());
        candidates.validate(&input(&example.text)).unwrap();
        // Zero requests is a valid reply.
        let empty = serde_json::to_string(&serde_json::json!({
            "requests": [], "constraints": [], "exclusions": [], "unresolved": []
        }))
        .unwrap();
        assert_eq!(Candidates::parse(&empty).unwrap(), Candidates::default());
    }

    #[test]
    fn intent_replies_outside_the_shape_are_refused() {
        assert!(!FX.intent.malformed.is_empty());
        for case in &FX.intent.malformed {
            assert!(
                Candidates::parse(&case.reply.to_string()).is_err(),
                "{}",
                case.why
            );
        }
    }

    #[test]
    fn intent_evidence_must_be_the_owners_own_words() {
        assert!(FX.intent.evidence.iter().any(|c| c.accepted));
        assert!(FX.intent.evidence.iter().any(|c| !c.accepted));
        for case in &FX.intent.evidence {
            let candidates = Candidates::parse(&case.reply.to_string()).unwrap();
            let result = candidates.validate(&input(&case.text));
            assert_eq!(result.is_ok(), case.accepted, "{}", case.why);
            // A refusal never repeats the owner's text or what the model claimed they said.
            let Err(error) = result else { continue };
            let shown = format!("{error:#}");
            let quotes = candidates.requests.iter().map(|r| r.evidence.trim());
            for quote in quotes.filter(|q| !q.is_empty()) {
                assert!(!shown.contains(quote), "{}", case.why);
            }
        }
    }

    #[tokio::test]
    async fn intent_unavailable_extractor_proposes_nothing() {
        let extractor: Box<dyn IntentExtractor> = Box::new(Unavailable);
        let example = &FX.intent.example;
        let candidates = extractor.extract(input(&example.text)).await.unwrap();
        assert_eq!(candidates, Candidates::default());
    }
}
