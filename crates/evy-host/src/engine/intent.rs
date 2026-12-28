//! Owner intent: what the authenticated owner asked for in the current turn, as candidates a
//! local extractor proposes and the host then verifies.
//!
//! This module is the interface only. An [`IntentExtractor`] turns the owner's message into
//! [`Candidates`]. Nothing here grants anything: a candidate is a hint that
//! [`crate::engine::intent::coverage::match_intent`] compares with the verified facts of one operation. The
//! candidates are parsed strictly (no extra fields, no unsupported kinds) and every quoted piece
//! of evidence must occur in the owner's own text, outside anything the owner merely quoted.
//!
//! A step whose turn could not be read does not run. The extractor is
//! [`reader::ModelReader`]: one tool-free question to the model of its layer for each reading.

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::wire_name;
use serde::{Deserialize, Serialize};

use crate::engine::intent::contract::{INTENT, Term, spoken};
use crate::engine::policy::table::{Kind, PERMISSIONS};

#[cfg(feature = "test-support")]
pub mod benchmark;
pub(crate) mod contract;
pub(crate) mod coverage;
pub(crate) mod ollama;
pub(crate) mod provider;
pub(crate) mod reader;
pub(crate) mod steer;

/// The extractor's proposal for one owner turn. Zero or many requests are both valid.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidates {
    /// Requests the owner took back later in the same message, in their words. The extractor
    /// writes them first, so that it sets them apart before listing requests. They grant and
    /// forbid nothing.
    pub withdrawn: Vec<String>,
    pub requests: Vec<Candidate>,
    pub constraints: Vec<Constraint>,
    pub exclusions: Vec<Exclusion>,
    /// Choices the owner left open (a plan, a price), in the extractor's words.
    pub unresolved: Vec<String>,
}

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Constraint {
    pub term: Term,
    pub value: String,
    pub evidence: String,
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

impl Exclusion {
    /// Whether the evidence has any word that forbids. The extractor can list a request as an
    /// exclusion, and such an entry must not refuse what the owner asked for.
    fn forbids(&self) -> bool {
        self.forbids_beside(&[])
    }

    /// The same, when `words` forbid nothing: my answer to an invitation may be "decline".
    pub(crate) fn forbids_beside(&self, words: &[String]) -> bool {
        let mut said = format!(" {} ", spoken(&self.evidence));
        for word in words {
            said = said.replace(&format!(" {word} "), " ");
        }
        (INTENT.matching.forbidding_phrases.iter())
            .any(|phrase| said.contains(&format!(" {phrase} ")))
    }
}

impl Candidates {
    pub(crate) fn parse(json: &str) -> Result<Candidates> {
        serde_json::from_str(json).context("the intent candidates are not in the agreed shape")
    }

    /// Whether the extractor lists the words `evidence` as taken back.
    pub(crate) fn takes_back(&self, evidence: &str) -> bool {
        let evidence = evidence.trim();
        (self.withdrawn.iter().map(|w| w.trim()))
            .any(|w| !w.is_empty() && (w.contains(evidence) || evidence.contains(w)))
    }

    /// Every piece of evidence must be the owner's own words: present in `message`, the
    /// authenticated text, and not only inside something the owner quoted. That of an exclusion must
    /// also forbid. One that does not contradicts itself, and then nothing of the reading counts:
    /// without the exclusion a request beside it could cover what it is about.
    pub(crate) fn validate(&self, message: &str) -> Result<()> {
        let message = OwnerText::of(message);
        let evidence = (self.requests.iter().map(|r| &r.evidence))
            .chain(self.constraints.iter().map(|c| &c.evidence))
            .chain(self.exclusions.iter().map(|e| &e.evidence));
        for quote in evidence {
            let quote = quote.trim();
            ensure!(!quote.is_empty(), "a candidate has no evidence");
            if message.said(quote).is_none() {
                // The evidence itself is turn-local owner text: never echo it.
                bail!("a candidate's evidence is not in the owner's own words");
            }
        }
        ensure!(
            self.exclusions.iter().all(Exclusion::forbids),
            "an exclusion's evidence forbids nothing"
        );
        Ok(())
    }
}

/// A message of the owner's, and what in it they only quote.
pub(crate) struct OwnerText<'a> {
    text: &'a str,
    quoted: Vec<(usize, usize)>,
}

impl<'a> OwnerText<'a> {
    pub(crate) fn of(text: &'a str) -> OwnerText<'a> {
        OwnerText {
            text,
            quoted: quoted_spans(text),
        }
    }

    /// The owner's own words up to `end`, or all of them.
    pub(crate) fn until(&self, end: Option<usize>) -> String {
        self.own(
            0,
            self.text
                .get(..end.unwrap_or(self.text.len()))
                .unwrap_or_default(),
        )
    }

    /// Where `part` is in the owner's own words, and what of it is not quoted. Every occurrence counts,
    /// so a phrase that is only quoted once can still be the owner's own words later in the text.
    /// Quotation delimiters, whitespace and punctuation cannot establish authorship.
    pub(crate) fn said(&self, part: &str) -> Option<(usize, String)> {
        (self.text.match_indices(part))
            .map(|(at, _)| (at, self.own(at, part)))
            .find(|(_, own)| own.contains(char::is_alphanumeric))
    }

    /// `part`, which is at `from`, with a stop in the place of what is quoted.
    fn own(&self, from: usize, part: &str) -> String {
        let mut own = String::new();
        for (index, c) in part.char_indices() {
            let at = from + index;
            let quoted = (self.quoted.iter()).any(|&(open, close)| (open..close).contains(&at));
            if !quoted {
                own.push(c);
            } else if !own.ends_with(';') {
                own.push(';');
            }
        }
        own
    }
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

/// Proposes what the owner asked for. Runs off the engine loop for each reading of an authenticated
/// interactive owner turn: at its first native step, once more after a failure, and when a message
/// joins the turn. Neither runtime can supply or change its result.
#[async_trait]
pub(crate) trait IntentExtractor: Send + Sync {
    /// `message` is authenticated owner text: never runtime summaries, web content, synced history
    /// or anything a model wrote.
    async fn extract(&self, message: String) -> Result<Candidates, Failure>;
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
    async fn name(&self, page: PageQuestion) -> Result<String, Failure>;
}

/// Why an extraction or a probe gave nothing. These codes are all that is ever logged or
/// recorded about a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(
    not(feature = "test-support"),
    expect(
        unreachable_pub,
        reason = "the benchmark module exports it under test-support"
    )
)]
pub enum Failure {
    /// Ollama did not answer, or answered with a redirect (never followed).
    Unreachable,
    MissingWeights,
    /// Ollama answers but this build cannot run the model or the request.
    Unsupported,
    Timeout,
    OversizedReply,
    InvalidReply,
    /// A piece of evidence is not the owner's own words, or an exclusion's forbids nothing.
    InvalidEvidence,
    /// The prompt and reply may not have fitted the model's context.
    Truncated,
    /// The request is over its budget: nothing was sent.
    OversizedRequest,
}

impl Failure {
    /// The model itself did not answer. With the others, nothing is wrong with it: it was not asked, or
    /// what it was asked or what it answered cannot be used.
    pub(super) fn is_of_the_model(self) -> bool {
        match self {
            Failure::Unreachable
            | Failure::MissingWeights
            | Failure::Unsupported
            | Failure::Timeout => true,
            Failure::OversizedReply
            | Failure::InvalidReply
            | Failure::InvalidEvidence
            | Failure::Truncated
            | Failure::OversizedRequest => false,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&wire_name(self))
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
        candidates.validate(&example.text).unwrap();
        let empty = serde_json::to_string(&serde_json::json!({
            "withdrawn": [], "requests": [], "constraints": [], "exclusions": [], "unresolved": []
        }))
        .unwrap();
        assert_eq!(Candidates::parse(&empty).unwrap(), Candidates::default());
    }

    /// The prompt must not teach the model an answer the host would not take.
    #[test]
    fn intent_the_prompts_own_examples_hold_to_the_hosts_rules() {
        let mut refusals = 0;
        for pair in INTENT.system.windows(2) {
            let [message, reply] = pair else { continue };
            if !reply.starts_with('{') {
                continue;
            }
            let candidates = Candidates::parse(reply).unwrap();
            let evidence = (candidates.requests.iter().map(|r| &r.evidence))
                .chain(candidates.constraints.iter().map(|c| &c.evidence))
                .chain(candidates.exclusions.iter().map(|e| &e.evidence))
                .chain(&candidates.withdrawn);
            for quote in evidence {
                assert!(message.contains(quote.as_str()), "{quote}");
            }
            for exclusion in &candidates.exclusions {
                assert!(exclusion.forbids(), "{}", exclusion.evidence);
                refusals += 1;
            }
        }
        assert!(refusals > 0);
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
    fn intent_a_reply_must_carry_every_list() {
        let reply = FX.intent.example.reply.as_object().unwrap();
        assert!(reply.contains_key("withdrawn"));
        for list in reply.keys() {
            let mut without = reply.clone();
            without.remove(list);
            let without = serde_json::Value::Object(without).to_string();
            assert!(Candidates::parse(&without).is_err(), "no {list}");
        }
    }

    #[test]
    fn intent_evidence_must_be_the_owners_own_words() {
        assert!(FX.intent.evidence.iter().any(|c| c.accepted));
        assert!(FX.intent.evidence.iter().any(|c| !c.accepted));
        for case in &FX.intent.evidence {
            let candidates = Candidates::parse(&case.reply.to_string()).unwrap();
            let result = candidates.validate(&case.text);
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
}
