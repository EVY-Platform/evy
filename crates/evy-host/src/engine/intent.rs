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
//! permission rules then decide ([`Unavailable`] is that case as an extractor).

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use serde::Deserialize;

use super::policy::{Kind, Terms};
use crate::contracts::PERMISSIONS;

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
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidates {
    pub requests: Vec<Candidate>,
    pub constraints: Vec<Constraint>,
    pub exclusions: Vec<Exclusion>,
    /// Choices the owner left open (a plan, a price), in the extractor's words.
    pub unresolved: Vec<String>,
}

/// One thing the owner may have asked for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Constraint {
    pub term: Term,
    pub value: String,
    pub evidence: String,
}

/// What a [`Constraint`] limits. `Other` is a condition the host cannot check, which therefore
/// covers nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Term {
    /// The most the owner agreed to pay, as a plain decimal.
    AmountLimit,
    Currency,
    Recurrence,
    Other,
}

/// Something the owner said not to do, including a correction of an earlier request.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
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
    async fn extract(&self, input: OwnerInput) -> Result<Candidates>;
}

/// No local extractor: every turn gets no candidates, so nothing is covered by inference.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Unavailable;

#[async_trait]
impl IntentExtractor for Unavailable {
    async fn extract(&self, _input: OwnerInput) -> Result<Candidates> {
        Ok(Candidates::default())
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
