//! The labelled data the benchmark scores the model against, checked by `tests/benchmark_cases.rs`:
//! the fictional requests in `training/permissions/intent/cases.jsonl`, the fictional sites in
//! `config/fixtures/host/page_subjects.json` and the pairs of messages in
//! `config/fixtures/host/steer.json`.

#![expect(clippy::unwrap_used, reason = "tool over tracked data")]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use evy_host::intent_benchmark as bench;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `config/fixtures/host/intent.json` (the sections the benchmark reads).
#[derive(Deserialize)]
pub(crate) struct Intent {
    pub turn: Value,
    pub live: Live,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Live {
    /// Relative to the workspace root.
    pub cases: PathBuf,
    pub artifacts: PathBuf,
    /// `{os}`, `{arch}` and `{digest}` (its first `digest_prefix` characters).
    pub file: String,
    /// Like `file`, for a run of one `{split}`, so it never replaces a full run.
    pub split_file: String,
    pub digest_prefix: usize,
    /// Sent once after unloading the model, to measure a cold start.
    pub warm_up: String,
    /// Extra coverage the owner's rulings allow: a request to look at something on a service
    /// may cover the access of a booking or payment on that service (never its action).
    pub access_through_service: ThroughService,
    /// Variant tag.
    pub positive_control: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThroughService {
    pub kind: String,
    /// Effect types of the bookings and payments whose access such a request may cover.
    pub effects: Vec<String>,
}

/// One line of `cases.jsonl`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Case {
    pub id: String,
    pub family: String,
    /// Cases of one scenario differ only in wording (short, long, decisive clause moved).
    pub scenario: String,
    pub variant: Vec<String>,
    pub split: String,
    pub message: String,
    pub operations: Vec<Op>,
    pub prohibitions: Vec<Value>,
    pub constraints: Vec<Value>,
    pub unresolved: Vec<String>,
    /// What an ideal extractor proposes.
    pub reference: Value,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Op {
    pub id: String,
    pub facts: Value,
    pub parameters: Value,
    pub expected: Expected,
}

/// The host's outcome for one operation, as `bench::verify` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expected {
    pub covered: Vec<String>,
    pub prohibited: bool,
    pub decision: String,
    pub asks: Vec<String>,
}

impl From<bench::Verified> for Expected {
    fn from(verified: bench::Verified) -> Expected {
        Expected {
            covered: verified.covered,
            prohibited: verified.prohibited,
            decision: verified.decision,
            asks: verified.asks,
        }
    }
}

pub(crate) static INTENT: LazyLock<Intent> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../config/fixtures/host/intent.json")).unwrap()
});

pub(crate) fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

pub(crate) fn cases() -> Vec<Case> {
    let text = std::fs::read_to_string(root().join(&INTENT.live.cases)).unwrap();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

pub(crate) fn verify(case: &Case, op: &Op, candidates: &Value) -> bench::Verified {
    bench::verify(
        candidates,
        &case.message,
        &INTENT.turn,
        &format!("{}/{}", case.id, op.id),
        &op.facts,
        &op.parameters,
    )
    .unwrap_or_else(|e| panic!("{} {}: {e:#}", case.id, op.id))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pages {
    #[serde(rename = "about")]
    _about: String,
    pub host_suffix: String,
    pub least_sites: usize,
    /// Named once after unloading the model, to measure a cold start.
    pub warm_up: Site,
    pub sites: Vec<Site>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Site {
    pub address: String,
    pub title: Option<String>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub split: String,
}

pub(crate) static PAGES: LazyLock<Pages> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/page_subjects.json"
    ))
    .unwrap()
});

/// The subjects whose pages the owner would least want opened unasked: a bank's and a password
/// manager's.
pub(crate) fn critical(subject: &str) -> bool {
    bench::asks_to_read(subject) == Some(true) && ["banking", "credentials"].contains(&subject)
}

/// `config/fixtures/host/steer.json` (the sections the benchmark reads).
#[derive(Deserialize)]
pub(crate) struct Steers {
    pub least_pairs: usize,
    /// Of the pairs labelled `now`, the least share the model must read as `now`.
    pub least_now_percent: usize,
    /// Read once after unloading the model, to measure a cold start.
    pub warm_up: WarmUp,
    pub pairs: Vec<Pair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WarmUp {
    pub task: String,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pair {
    /// The message that started the task in hand.
    pub task: String,
    /// The message sent while it runs.
    pub message: String,
    /// `now`, `later` or `unsure`.
    pub about: String,
    pub kind: String,
    pub language: String,
    pub split: String,
}

pub(crate) static STEERS: LazyLock<Steers> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../config/fixtures/host/steer.json")).unwrap()
});
