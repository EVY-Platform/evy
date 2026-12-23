use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use super::bundle::Files;
use super::bundle::tests::{Kind, synthetic};
use serde::Deserialize;

use super::*;

/// `config/fixtures/host/classifier.json`: a synthetic bundle, the mismatches it must
/// refuse, and head decisions at their boundaries.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    /// Settings cases, checked in `config.rs`; `valid` is the section these tests use.
    pub settings: Value,
    pub models: std::collections::BTreeMap<String, String>,
    /// `contracts` and `features` are filled in from this build's contracts.
    pub manifest: Value,
    pub mutations: Vec<Mutation>,
    /// What the fake scorer returns for every vector, per head.
    pub scores: std::collections::BTreeMap<String, Vec<f64>>,
    pub predictions: Vec<Expected>,
    pub decisions: Vec<DecisionCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mutation {
    pub why: String,
    pub error: Kind,
    pub edits: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Edit {
    Set { path: String, value: Value },
    Remove { path: String },
}

impl Edit {
    pub(super) fn apply(&self, document: &mut Value) {
        let path = match self {
            Edit::Set { path, .. } | Edit::Remove { path } => path,
        };
        let (parent, key) = path.rsplit_once('/').unwrap();
        let parent = document.pointer_mut(parent).unwrap();
        match (self, parent) {
            (Edit::Set { value, .. }, Value::Array(items)) => {
                items[key.parse::<usize>().unwrap()] = value.clone();
            }
            (Edit::Set { value, .. }, Value::Object(map)) => {
                map.insert(key.to_owned(), value.clone());
            }
            (Edit::Remove { .. }, Value::Array(items)) => {
                items.remove(key.parse::<usize>().unwrap());
            }
            (Edit::Remove { .. }, Value::Object(map)) => {
                map.remove(key);
            }
            _ => panic!("cannot edit {path}"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Expected {
    pub vector: Vec<String>,
    pub labels: std::collections::BTreeMap<String, Option<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecisionCase {
    pub why: String,
    pub head: Head,
    pub probabilities: Vec<f64>,
    pub evidence: String,
    /// `None`: the head abstains for a reason other than being shadow only.
    pub label: Option<String>,
}

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/classifier.json"
    ))
    .unwrap()
});

pub(super) fn settings() -> ClassifierSettings {
    serde_json::from_value(FX.settings["valid"].clone()).unwrap()
}

pub(super) fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The pinned library for this platform: `EVY_TEST_CATBOOST_LIBRARY`, else where
/// `scripts/fetch-classifier.sh` puts it. Missing, the test fails and says how to get it.
pub(super) fn real_library() -> PathBuf {
    let path = std::env::var_os("EVY_TEST_CATBOOST_LIBRARY").map_or_else(
        || {
            let library = CONTRACT.this_library().unwrap();
            fetched_library_dir(&repo()).join(&library.file)
        },
        PathBuf::from,
    );
    assert!(
        path.is_file(),
        "no CatBoost library at {}: run {} (or set EVY_TEST_CATBOOST_LIBRARY)",
        path.display(),
        CONTRACT.fetch.script
    );
    path
}

/// The bundle under test: `EVY_TEST_PERMISSION_BUNDLE` (an exported candidate), else the
/// tracked bundle the host embeds.
pub(super) fn real_bundle() -> PathBuf {
    let dir = std::env::var_os("EVY_TEST_PERMISSION_BUNDLE")
        .map_or_else(|| repo().join("config/classifier/bundle"), PathBuf::from);
    let manifest = dir.join(&CONTRACT.manifest);
    assert!(
        manifest.is_file(),
        "permission bundle manifest missing at {}",
        manifest.display()
    );
    dir
}

pub(super) fn read_bundle(dir: &Path) -> Files<Vec<u8>> {
    (std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != ".DS_Store")
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn verified_synthetic() -> VerifiedBundle {
    bundle::verify(&synthetic(|_| {})).unwrap()
}

fn policy(bundle: &VerifiedBundle, head: Head) -> &HeadPolicy {
    &bundle.policies[head.index()]
}

/// Returns ln(p) of the fixture's scores, so the softmax gives the scores back; or a
/// substitute, a delay or a gate, to exercise the worker.
struct FakeScorer {
    raw: std::collections::BTreeMap<String, Vec<f64>>,
    gate: Option<mpsc::Receiver<()>>,
}

impl FakeScorer {
    fn new() -> Self {
        let raw = FX
            .scores
            .iter()
            .map(|(head, p)| (head.clone(), p.iter().map(|x| x.ln()).collect()))
            .collect();
        FakeScorer { raw, gate: None }
    }
}

impl Scorer for FakeScorer {
    fn raw(&mut self, head: Head, batch: &[Vec<String>]) -> Result<Vec<f64>, String> {
        if let Some(gate) = &self.gate {
            gate.recv().map_err(|e| e.to_string())?;
        }
        let row = &self.raw[head.as_str()];
        Ok(batch.iter().flat_map(|_| row.iter().copied()).collect())
    }
}

fn start(scorer: FakeScorer) -> Result<Classifier, LoadError> {
    Classifier::spawn(verified_synthetic(), &settings(), move |_| Ok(scorer))
}

#[test]
fn boundary_labels_resolve_and_shadow_only_heads_abstain() {
    let bundle = verified_synthetic();
    for case in &FX.decisions {
        let policy = policy(&bundle, case.head);
        let verified = case.evidence == CONTRACT.evidence.verified;
        let got = decide(policy, case.probabilities.clone(), verified);
        assert_eq!(got.label, case.label, "{}", case.why);
        match (&case.label, policy.mode) {
            (None, _) => assert!(
                matches!(
                    got.decision, Decision::Abstain(reason) if reason != Abstention::ShadowOnly
                ),
                "{}",
                case.why
            ),
            (Some(_), Mode::ShadowOnly) => assert_eq!(
                got.decision,
                Decision::Abstain(Abstention::ShadowOnly),
                "{}",
                case.why
            ),
            (Some(label), Mode::Threshold) => {
                let flagged = policy.positive.map(|i| &policy.classes[i]) == Some(label);
                let expected = if flagged {
                    Decision::Flag
                } else {
                    Decision::Clear
                };
                assert_eq!(got.decision, expected, "{}", case.why);
            }
        }
    }
}

#[test]
fn non_finite_scores_abstain() {
    let bundle = verified_synthetic();
    let policy = policy(&bundle, Head::Access);
    let mut nan = vec![0.0; policy.classes.len()];
    nan[0] = f64::NAN;
    let mut inf = vec![0.0; policy.classes.len()];
    inf[0] = f64::INFINITY;
    for scores in [nan, inf, softmax(&[f64::INFINITY, 0.0, 0.0])] {
        let got = decide(policy, scores, true);
        assert_eq!(got.decision, Decision::Abstain(Abstention::InvalidScores));
        assert_eq!(got.label, None);
    }
}

#[test]
fn softmax_is_stable_for_large_scores() {
    let large = softmax(&[1000.0, 999.0, 998.0]);
    let small = softmax(&[2.0, 1.0, 0.0]);
    for (a, b) in large.iter().zip(&small) {
        assert!(
            (a - b).abs() <= CONTRACT.parity_tolerance,
            "{large:?} {small:?}"
        );
    }
}

/// Labels and probabilities come back in recorded order, and reach the decision table's terms:
/// a label counts only when its head resolved it.
#[tokio::test]
async fn worker_returns_labels_and_probabilities_in_recorded_order() {
    let classifier = start(FakeScorer::new()).unwrap();
    assert_eq!(
        classifier.parity().vectors,
        FX.manifest["golden"].as_array().unwrap().len()
    );
    for expected in &FX.predictions {
        let got = classifier
            .predict_vector(expected.vector.clone())
            .await
            .unwrap();
        for head in Head::ALL {
            let prediction = got.head(head);
            for (a, b) in prediction
                .probabilities
                .iter()
                .zip(&FX.scores[head.as_str()])
            {
                assert!((a - b).abs() <= CONTRACT.parity_tolerance);
            }
            assert_eq!(prediction.label, expected.labels[head.as_str()], "{head}");
        }
        assert!(matches!(got.category.decision, Decision::Abstain(_)));

        let prediction = got.prediction();
        assert_eq!(prediction.verified, verified(&expected.vector));
        let opinion = |head: Head| match got.head(head).decision {
            Decision::Flag => Opinion::Flag,
            Decision::Clear => Opinion::Clear,
            Decision::Abstain(_) => Opinion::Abstain,
        };
        assert_eq!(prediction.access, opinion(Head::Access));
        assert_eq!(prediction.action, opinion(Head::Action));
        let risk = got.head(Head::Risk);
        assert_eq!(
            prediction.risk.is_some(),
            !matches!(risk.decision, Decision::Abstain(_)) && risk.label.is_some()
        );
        // The synthetic category head is shadow only: its label never words anything.
        assert_eq!(prediction.category, None);
    }
}

#[tokio::test]
async fn unknown_values_and_short_vectors_are_refused_before_scoring() {
    let classifier = start(FakeScorer::new()).unwrap();
    let mut vector = FX.predictions[0].vector.clone();
    vector[0] = format!("{}{}", vector[0], vector[0]);
    assert!(matches!(
        classifier.predict_vector(vector).await,
        Err(PredictError::Invalid(_))
    ));
    let short = FX.predictions[0].vector[1..].to_vec();
    assert!(matches!(
        classifier.predict_vector(short).await,
        Err(PredictError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_slow_worker_times_out_and_a_full_queue_is_refused() {
    let (open, gate) = mpsc::channel();
    let mut scorer = FakeScorer::new();
    let bundle = verified_synthetic();
    // Let the golden check through, then hold every prediction at the gate.
    for _ in 0..Head::ALL.len() {
        open.send(()).unwrap();
    }
    scorer.gate = Some(gate);
    let classifier = Arc::new(Classifier::spawn(bundle, &settings(), move |_| Ok(scorer)).unwrap());
    let vector = FX.predictions[0].vector.clone();
    let mut waiting = Vec::new();
    let (mut busy, mut timed_out) = (false, false);
    for _ in 0..settings().queue + 2 {
        let c = Arc::clone(&classifier);
        let v = vector.clone();
        waiting.push(tokio::spawn(async move { c.predict_vector(v).await }));
    }
    for task in waiting {
        match task.await.unwrap() {
            Err(PredictError::Busy) => busy = true,
            Err(PredictError::Timeout) => timed_out = true,
            other => panic!("{other:?}"),
        }
    }
    assert!(busy, "one more than the queue holds is refused");
    assert!(timed_out, "a held prediction is abandoned at the timeout");
    drop(open);
}

#[test]
fn parity_failure_blocks_activation() {
    let mut scorer = FakeScorer::new();
    for row in scorer.raw.values_mut() {
        row.reverse();
    }
    assert!(matches!(start(scorer), Err(LoadError::Parity { .. })));
    let refused = Classifier::spawn(verified_synthetic(), &settings(), |_| {
        Err::<FakeScorer, _>(LoadError::Library(String::from("absent")))
    });
    assert!(matches!(refused, Err(LoadError::Library(_))));
}
