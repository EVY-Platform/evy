//! Four CatBoost heads for access, action, risk and category, scoring every native operation.
//!
//! [`projection`] turns the facts the host verified into the inputs, in the order shared with
//! Python. [`bundle`] checks the packaged export, which the host embeds and stages under the data
//! directory by digest, before a worker loads the model bytes with the pinned native library
//! ([`native`]). The worker owns all native handles.
//!
//! The worker checks probability drift against the export, then applies the same Rust
//! decision function to both sets of scores. Even drift within tolerance can change a
//! decision. Separate fixtures check labels against Python's `apply_head`. A shadow-only
//! head keeps a resolved label for comparison and abstains.
//!
//! The bounded queue rejects excess jobs immediately. The timeout includes queueing,
//! and the worker skips queued jobs whose callers have gone away.
//!
//! Each prediction is turned into the decision table's terms ([`policy::Prediction`]) and
//! joined with the table's answer by [`policy::join`]: it can add a check, never remove one. A
//! classifier that cannot start, or a prediction that fails, leaves the table's answer.

mod bundle;
mod features;
mod native;
pub(crate) mod projection;
#[cfg(test)]
mod replay;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Map;
use serde_json::Value;
use tokio::sync::oneshot;

use super::policy::{self, Category, Opinion, Risk};
use crate::config::ClassifierSettings;
use bundle::{CONTRACT, Golden, HeadPolicy, Mode, VerifiedBundle};

/// The four heads, in bundle order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Head {
    Access,
    Action,
    Risk,
    Category,
}

impl Head {
    const ALL: [Head; 4] = [Head::Access, Head::Action, Head::Risk, Head::Category];

    /// The head's name in the contracts and the bundle.
    fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(Head, &'static str); 4]> =
            LazyLock::new(|| crate::contracts::wire_names(Head::ALL));
        NAMES
            .iter()
            .find(|(h, _)| *h == self)
            .map(|(_, name)| *name)
            .unwrap_or_default()
    }

    /// Position in [`Head::ALL`].
    fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which compiled-in contract a bundle disagrees with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Contract {
    Features,
    Policy,
}

/// Why the classifier is not active. Every variant blocks activation; none affects the rules.
#[derive(Debug)]
pub(crate) enum LoadError {
    Missing(PathBuf),
    Unreadable(PathBuf, String),
    TooLarge(PathBuf),
    Malformed(String),
    /// Heads, their classes or their model files belong to another head.
    SwappedHeads,
    StaleContract(Contract),
    FeatureDimension {
        expected: usize,
        found: usize,
    },
    /// The feature at this position is not the contract's.
    FeatureOrder(usize),
    ClassOrder(Head),
    /// A model scores a different number of classes than its head records.
    ModelDimension {
        head: Head,
        expected: usize,
        found: usize,
    },
    /// A threshold, margin, mode or abstention list is missing or impossible.
    Policy(Head, String),
    /// The calibrated policy differs from the one the manifest's digest covers.
    AlteredPolicy,
    Checksum(Head),
    /// A value outside this field's vocabulary.
    UnknownValue(String),
    /// The native library is missing, not the pinned build, or lacks a symbol.
    Library(String),
    /// The native library refused a model.
    Native(Head, String),
    /// Native probabilities drifted beyond the contract's tolerance from the exported ones.
    Parity {
        head: Head,
        drift: f64,
    },
    /// Within tolerance, resolving the exported scores with the same function disagreed.
    Decision {
        head: Head,
        id: String,
    },
    Worker(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Missing(path) => write!(f, "{} is missing", path.display()),
            LoadError::Unreadable(path, e) => write!(f, "cannot read {}: {e}", path.display()),
            LoadError::TooLarge(path) => write!(f, "{} exceeds the file limit", path.display()),
            LoadError::Malformed(e) => write!(f, "malformed bundle manifest: {e}"),
            LoadError::SwappedHeads => f.write_str("the bundle's heads are swapped"),
            LoadError::StaleContract(Contract::Features) => {
                f.write_str("the bundle was exported against another feature contract")
            }
            LoadError::StaleContract(Contract::Policy) => {
                f.write_str("the bundle was exported against another permission policy")
            }
            LoadError::FeatureDimension { expected, found } => {
                write!(f, "{found} features where the contract has {expected}")
            }
            LoadError::FeatureOrder(position) => {
                write!(f, "feature {position} differs from the contract")
            }
            LoadError::ClassOrder(head) => {
                write!(f, "the {head} classes differ from the contract")
            }
            LoadError::ModelDimension {
                head,
                expected,
                found,
            } => write!(
                f,
                "the {head} model scores {found} classes where the bundle records {expected}"
            ),
            LoadError::Policy(head, reason) => write!(f, "the {head} policy is invalid: {reason}"),
            LoadError::AlteredPolicy => {
                f.write_str("the calibrated thresholds differ from the manifest's policy digest")
            }
            LoadError::Checksum(head) => write!(f, "the {head} model's digest differs"),
            LoadError::UnknownValue(field) => {
                write!(f, "{field} has a value outside its vocabulary")
            }
            LoadError::Library(e) => write!(f, "native classifier library: {e}"),
            LoadError::Native(head, e) => write!(f, "the {head} model did not load: {e}"),
            LoadError::Parity { head, drift } => {
                write!(
                    f,
                    "the {head} head drifts {drift:e} from the exported probabilities"
                )
            }
            LoadError::Decision { head, id } => {
                write!(
                    f,
                    "the {head} head decides {id} differently from the exported scores"
                )
            }
            LoadError::Worker(e) => write!(f, "classifier worker: {e}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Why one prediction has no result. The caller carries on with the rules alone.
#[derive(Debug, PartialEq)]
enum PredictError {
    /// The facts do not fit the feature contract.
    Invalid(String),
    /// The queue is full.
    Busy,
    Timeout,
    /// The worker has stopped.
    Stopped,
    /// The native library failed to score.
    Scoring(String),
}

impl fmt::Display for PredictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PredictError::Invalid(e) => write!(f, "invalid classifier input: {e}"),
            PredictError::Busy => f.write_str("the classifier is busy"),
            PredictError::Timeout => f.write_str("the classifier did not answer in time"),
            PredictError::Stopped => f.write_str("the classifier has stopped"),
            PredictError::Scoring(e) => write!(f, "the classifier failed: {e}"),
        }
    }
}

impl std::error::Error for PredictError {}

/// Why a head did not resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Abstention {
    /// Not finite, or not summing to one.
    InvalidScores,
    /// The adapter did not verify the operation's effects.
    MissingEvidence,
    UnknownClass,
    /// The top two classes are closer than the frozen margin.
    LowMargin,
    /// The winning class had no calibration support.
    UnsupportedClass,
    /// The head is not calibrated: probabilities only.
    ShadowOnly,
}

/// What one head says about an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    /// The head's positive class (sensitive access, consequential action, high risk).
    Flag,
    /// Resolved without flagging.
    Clear,
    Abstain(Abstention),
}

/// One head's probabilities and decision.
#[derive(Clone, Debug, PartialEq)]
struct HeadPrediction {
    /// Recorded class order.
    pub classes: Vec<String>,
    pub probabilities: Vec<f64>,
    /// The most probable class (the first of equals).
    pub top: String,
    /// Its lead over the runner-up.
    pub margin: f64,
    /// The label `apply_head` resolves: the flagged class at or above the threshold, else the
    /// top class. `None` when the head abstains for a reason other than being shadow only.
    /// A shadow-only head keeps this label and still abstains.
    pub label: Option<String>,
    pub decision: Decision,
}

/// The four heads' answers for one operation.
#[derive(Clone, Debug, PartialEq)]
struct Predictions {
    pub access: HeadPrediction,
    pub action: HeadPrediction,
    pub risk: HeadPrediction,
    pub category: HeadPrediction,
}

impl Predictions {
    fn score(
        scorer: &mut dyn Scorer,
        policies: &[HeadPolicy],
        vector: Vec<String>,
    ) -> Result<Self, String> {
        let verified = vector[CONTRACT.evidence_index()] == CONTRACT.evidence.verified;
        let batch = [vector];
        let mut score = |head: Head| -> Result<HeadPrediction, String> {
            let policy = &policies[head.index()];
            let mut rows = probabilities(scorer, policy, &batch)?;
            Ok(decide(
                policy,
                rows.pop().expect("one input vector"),
                verified,
            ))
        };
        Ok(Self {
            access: score(Head::Access)?,
            action: score(Head::Action)?,
            risk: score(Head::Risk)?,
            category: score(Head::Category)?,
        })
    }

    /// The four answers in the decision table's terms. `verified`: the adapter verified the
    /// operation's target and effect (the evidence input).
    fn prediction(&self, verified: bool) -> policy::Prediction {
        let opinion = |p: &HeadPrediction| match p.decision {
            Decision::Flag => Opinion::Flag,
            Decision::Clear => Opinion::Clear,
            Decision::Abstain(_) => Opinion::Abstain,
        };
        // A label counts only when the head resolved it; a shadow-only head's does not.
        let resolved = |p: &HeadPrediction| {
            matches!(p.decision, Decision::Flag | Decision::Clear)
                .then(|| p.label.clone())
                .flatten()
        };
        policy::Prediction {
            access: opinion(&self.access),
            action: opinion(&self.action),
            risk: resolved(&self.risk)
                .and_then(|label| serde_json::from_value::<Risk>(Value::String(label)).ok()),
            category: resolved(&self.category)
                .and_then(|label| Category::try_from(label).ok())
                .filter(Category::is_known),
            verified,
        }
    }

    #[cfg(test)]
    fn head(&self, head: Head) -> &HeadPrediction {
        match head {
            Head::Access => &self.access,
            Head::Action => &self.action,
            Head::Risk => &self.risk,
            Head::Category => &self.category,
        }
    }
}

/// Numerically stable softmax: the largest score is subtracted before exponentiating.
fn softmax(raw: &[f64]) -> Vec<f64> {
    let max = raw.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = raw.iter().map(|x| (x - max).exp()).collect();
    let sum: f64 = exps.iter().sum();
    exps.into_iter().map(|e| e / sum).collect()
}

/// Python's `math.isclose`.
fn is_close(a: f64, b: f64) -> bool {
    let t = &CONTRACT.margin_tolerance;
    (a - b).abs() <= f64::max(t.relative * f64::max(a.abs(), b.abs()), t.absolute)
}

/// Resolve one head as `evaluate.apply_head` does; shadow-only heads then abstain.
fn decide(policy: &HeadPolicy, probabilities: Vec<f64>, evidence_verified: bool) -> HeadPrediction {
    let p = &probabilities;
    let mut order: Vec<usize> = (0..p.len()).collect();
    // Stable: equal probabilities keep class order, as Python's sorted does.
    order.sort_by(|&a, &b| p[b].partial_cmp(&p[a]).unwrap_or(std::cmp::Ordering::Equal));
    let top = order.first().copied().unwrap_or_default();
    let best = p.get(top).copied().unwrap_or(f64::NAN);
    let second = order.get(1).map(|&i| p[i]).unwrap_or_default();
    let margin = best - second;
    let finite = !p.is_empty()
        && p.len() == policy.classes.len()
        && p.iter().all(|x| x.is_finite())
        && (p.iter().sum::<f64>() - 1.0).abs() <= CONTRACT.probability_sum_tolerance;
    let reason = if !finite {
        Some(Abstention::InvalidScores)
    } else if !evidence_verified {
        Some(Abstention::MissingEvidence)
    } else if policy.unknown == Some(top) {
        Some(Abstention::UnknownClass)
    } else if policy
        .margin
        .is_some_and(|m| margin < m && !is_close(margin, m))
    {
        Some(Abstention::LowMargin)
    } else if policy.abstain_classes.contains(&policy.classes[top]) {
        Some(Abstention::UnsupportedClass)
    } else {
        None
    };
    let resolved =
        reason
            .is_none()
            .then(|| match (policy.mode, policy.positive, policy.threshold) {
                (Mode::Threshold, Some(positive), Some(threshold)) if p[positive] >= threshold => {
                    positive
                }
                _ => top,
            });
    let decision = match (reason, policy.mode) {
        (Some(reason), _) => Decision::Abstain(reason),
        (None, Mode::ShadowOnly) => Decision::Abstain(Abstention::ShadowOnly),
        (None, Mode::Threshold) if resolved == policy.positive => Decision::Flag,
        (None, Mode::Threshold) => Decision::Clear,
    };
    HeadPrediction {
        top: policy.classes.get(top).cloned().unwrap_or_default(),
        label: resolved.map(|i| policy.classes[i].clone()),
        classes: policy.classes.clone(),
        probabilities,
        margin,
        decision,
    }
}

/// Raw scores for a batch of checked vectors. Lives on the worker thread only.
trait Scorer {
    /// Row-major raw scores, one row of the head's class count per vector.
    fn raw(&mut self, head: Head, batch: &[Vec<String>]) -> Result<Vec<f64>, String>;
}

/// Probabilities of every vector in `batch` for `head`, in recorded class order.
fn probabilities(
    scorer: &mut dyn Scorer,
    policy: &HeadPolicy,
    batch: &[Vec<String>],
) -> Result<Vec<Vec<f64>>, String> {
    let width = policy.classes.len();
    let raw = scorer.raw(policy.head, batch)?;
    if raw.len() != width * batch.len() {
        return Err(format!(
            "{} {} scores for {} vectors",
            raw.len(),
            policy.head,
            batch.len()
        ));
    }
    Ok(raw.chunks(width).map(softmax).collect())
}

/// Largest absolute probability drift from the exported scores, per head.
#[derive(Clone, Debug, PartialEq)]
struct ParityReport {
    pub vectors: usize,
    /// In [`Head::ALL`] order.
    pub max_drift: Vec<f64>,
}

impl ParityReport {
    fn drift(&self, head: Head) -> f64 {
        self.max_drift[head.index()]
    }
}

/// Score every golden vector. Drift beyond tolerance is refused. Both probability vectors are
/// resolved here, so a decision that moves is refused too; this is not Python's evaluator.
fn check_parity(
    scorer: &mut dyn Scorer,
    policies: &[HeadPolicy],
    golden: &[Golden],
) -> Result<ParityReport, LoadError> {
    let evidence = CONTRACT.evidence_index();
    let batch: Vec<Vec<String>> = golden.iter().map(|g| g.vector.clone()).collect();
    let mut max_drift = Vec::with_capacity(policies.len());
    for policy in policies {
        let head = policy.head;
        let scored =
            probabilities(scorer, policy, &batch).map_err(|e| LoadError::Native(head, e))?;
        let mut drift = 0.0_f64;
        for (vector, (ours, item)) in batch.iter().zip(scored.into_iter().zip(golden)) {
            let theirs = item.expected(head);
            for (a, b) in ours.iter().zip(theirs) {
                let d = (a - b).abs();
                // A NaN drift is never within tolerance.
                drift = if d.is_nan() { f64::NAN } else { drift.max(d) };
            }
            if drift.is_nan() || drift > CONTRACT.parity_tolerance {
                return Err(LoadError::Parity { head, drift });
            }
            let verified = vector[evidence] == CONTRACT.evidence.verified;
            let mine = decide(policy, ours, verified);
            let from_exported_scores = decide(policy, theirs.to_vec(), verified);
            if (mine.label, mine.decision)
                != (from_exported_scores.label, from_exported_scores.decision)
            {
                return Err(LoadError::Decision {
                    head,
                    id: item.id.clone(),
                });
            }
        }
        max_drift.push(drift);
    }
    Ok(ParityReport {
        vectors: golden.len(),
        max_drift,
    })
}

type Reply = Result<Predictions, String>;

struct Job {
    vector: Vec<String>,
    reply: oneshot::Sender<Reply>,
}

/// A loaded, parity-checked classifier. Dropping it stops the worker once its current
/// prediction ends. The worker owns the policies and returns each prediction itself.
#[derive(Debug)]
pub(crate) struct Classifier {
    jobs: mpsc::SyncSender<Job>,
    timeout: Duration,
    parity: ParityReport,
}

impl Classifier {
    /// Verify the bundle in `bundle_dir`, load the native `library` and the models on a new
    /// worker and check parity. Blocking: call it from `spawn_blocking` or a startup thread.
    fn load(
        settings: &ClassifierSettings,
        bundle_dir: &Path,
        library: &Path,
    ) -> Result<Self, LoadError> {
        let bundle = bundle::verify(bundle_dir, settings.max_file_bytes)?;
        let library = library.to_owned();
        Self::spawn(bundle, settings, move |bundle| {
            native::Models::load(&library, bundle)
        })
    }

    /// Start the worker: `factory` builds the scorer on it from the verified bundle, and the
    /// golden vectors are checked before the first request is accepted. After parity the worker
    /// keeps the policies and answers with predictions.
    fn spawn<S, F>(
        bundle: VerifiedBundle,
        settings: &ClassifierSettings,
        factory: F,
    ) -> Result<Self, LoadError>
    where
        S: Scorer,
        F: FnOnce(&VerifiedBundle) -> Result<S, LoadError> + Send + 'static,
    {
        let (jobs, queue) = mpsc::sync_channel::<Job>(settings.queue);
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name(String::from("evy-classifier"))
            .spawn(move || {
                let mut scorer = match factory(&bundle) {
                    Ok(scorer) => scorer,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                drop(bundle.models);
                let report = check_parity(&mut scorer, &bundle.policies, &bundle.golden);
                let policies = bundle.policies;
                drop(bundle.golden);
                let ok = report.is_ok();
                if ready.send(report).is_err() || !ok {
                    return;
                }
                while let Ok(job) = queue.recv() {
                    if job.reply.is_closed() {
                        continue; // cancelled or timed out while queued
                    }
                    let _ = job
                        .reply
                        .send(Predictions::score(&mut scorer, &policies, job.vector));
                }
            })
            .map_err(|e| LoadError::Worker(e.to_string()))?;
        let parity = started
            .recv()
            .map_err(|_| LoadError::Worker(String::from("stopped while starting")))??;
        Ok(Classifier {
            jobs,
            timeout: settings.timeout,
            parity,
        })
    }

    /// How closely the native scores matched the exported probabilities on the golden vectors.
    #[cfg(test)]
    fn parity(&self) -> &ParityReport {
        &self.parity
    }

    /// One line for the log: how many golden vectors matched, and the largest drift per head.
    pub(crate) fn describe(&self) -> String {
        let drift: Vec<String> = Head::ALL
            .into_iter()
            .map(|head| format!("{head} {:e}", self.parity.drift(head)))
            .collect();
        format!(
            "{} golden vectors within {:e} ({})",
            self.parity.vectors,
            CONTRACT.parity_tolerance,
            drift.join(", ")
        )
    }

    /// Encode verified facts and predict. Encoding checks keys, types and vocabulary; the queue
    /// does not check the vector again.
    #[cfg(test)]
    async fn predict(&self, facts: &Map<String, Value>) -> Result<Predictions, PredictError> {
        let vector =
            features::encode(facts).map_err(|e| PredictError::Invalid(format!("{e:#}")))?;
        self.enqueue(vector).await
    }

    /// Predict one projected vector. Width and vocabulary are checked here.
    async fn predict_vector(&self, vector: Vec<String>) -> Result<Predictions, PredictError> {
        bundle::check_vector(&vector).map_err(|e| PredictError::Invalid(e.to_string()))?;
        self.enqueue(vector).await
    }

    /// Queue a vector whose width and vocabulary were already checked.
    async fn enqueue(&self, vector: Vec<String>) -> Result<Predictions, PredictError> {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .try_send(Job { vector, reply })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => PredictError::Busy,
                mpsc::TrySendError::Disconnected(_) => PredictError::Stopped,
            })?;
        tokio::time::timeout(self.timeout, answer)
            .await
            .map_err(|_| PredictError::Timeout)?
            .map_err(|_| PredictError::Stopped)?
            .map_err(PredictError::Scoring)
    }
}

/// Stage the packaged bundle under `data_dir` by digest and verify it, load the pinned library
/// for this platform from `library_dir` and check parity with the golden vectors. Blocking: the
/// engine calls it on a blocking thread at every start. An error leaves the decision table alone
/// in charge.
pub(crate) fn start(
    settings: &ClassifierSettings,
    data_dir: &Path,
    library_dir: &Path,
) -> Result<Classifier, LoadError> {
    let staged = bundle::stage(&settings.bundle_dir(data_dir))?;
    let library = library_dir.join(&CONTRACT.this_library()?.file);
    Classifier::load(settings, &staged, &library).map_err(|e| match e {
        LoadError::Library(reason) if !library.exists() => {
            LoadError::Library(format!("{reason}; {} downloads it", CONTRACT.fetch.script))
        }
        other => other,
    })
}

/// Scores one operation's projected inputs, in the decision table's terms.
#[async_trait]
pub(crate) trait Score: Send + Sync {
    /// An error is the reason there is no prediction, for the log only.
    async fn score(&self, vector: Vec<String>) -> Result<policy::Prediction, String>;
}

#[async_trait]
impl Score for Classifier {
    async fn score(&self, vector: Vec<String>) -> Result<policy::Prediction, String> {
        let verified = verified(&vector);
        let predictions = self
            .predict_vector(vector)
            .await
            .map_err(|e| e.to_string())?;
        Ok(predictions.prediction(verified))
    }
}

/// Whether projected inputs say the adapter verified the operation's target and effect.
pub(crate) fn verified(vector: &[String]) -> bool {
    vector
        .get(CONTRACT.evidence_index())
        .is_some_and(|evidence| *evidence == CONTRACT.evidence.verified)
}

/// Where `scripts/fetch-classifier.sh` puts the library by default for the repository at
/// `root`: in Cargo's target directory, as the script finds it.
pub fn fetched_library_dir(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(&CONTRACT.fetch.target));
    target.join(&CONTRACT.fetch.dir)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, LazyLock};

    use super::bundle::tests::{Kind, write_synthetic};
    use super::*;

    /// `config/fixtures/host/classifier.json`: a synthetic bundle, the mismatches it must
    /// refuse, and decisions computed by `training/permissions/evaluate.py`.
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
        /// A file limit below every bundle file.
        pub tiny_file_bytes: u64,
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
        /// `None`: Python abstains.
        pub label: Option<String>,
    }

    pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/classifier.json"
        ))
        .unwrap()
    });

    /// The fixture's accepted settings.
    pub(super) fn settings() -> ClassifierSettings {
        serde_json::from_value(FX.settings["valid"].clone()).unwrap()
    }

    pub(super) fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The pinned library for this platform: `EVY_TEST_CATBOOST_LIBRARY`, else where
    /// `scripts/fetch-classifier.sh` puts it. Missing, the test fails and says how to get it.
    pub(super) fn real_library() -> PathBuf {
        let path = std::env::var_os("EVY_TEST_CATBOOST_LIBRARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let library = CONTRACT.this_library().unwrap();
                fetched_library_dir(&repo()).join(&library.file)
            });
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
            .map(PathBuf::from)
            .unwrap_or_else(|| repo().join("config/classifier/bundle"));
        let manifest = dir.join(&CONTRACT.manifest);
        assert!(
            manifest.is_file(),
            "permission bundle manifest missing at {}",
            manifest.display()
        );
        dir
    }

    /// Work on a copy so a mutation test cannot change the bundle under test.
    pub(super) fn copy_bundle(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        for entry in std::fs::read_dir(real_bundle()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
    }

    fn synthetic() -> (tempfile::TempDir, VerifiedBundle) {
        let tmp = tempfile::tempdir().unwrap();
        write_synthetic(tmp.path(), |_| {});
        let bundle = bundle::verify(tmp.path(), settings().max_file_bytes).unwrap();
        (tmp, bundle)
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
                let _ = gate.recv();
            }
            let row = &self.raw[head.as_str()];
            Ok(batch.iter().flat_map(|_| row.iter().copied()).collect())
        }
    }

    fn start(scorer: FakeScorer) -> Result<Classifier, LoadError> {
        let (_tmp, bundle) = synthetic();
        Classifier::spawn(bundle, &settings(), move |_| Ok(scorer))
    }

    #[test]
    fn boundary_labels_match_python_and_shadow_only_heads_abstain() {
        let (_tmp, bundle) = synthetic();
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
        let (_tmp, bundle) = synthetic();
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
        }
    }

    #[tokio::test]
    async fn unknown_values_and_leaked_keys_are_refused_before_scoring() {
        let classifier = start(FakeScorer::new()).unwrap();
        let mut vector = FX.predictions[0].vector.clone();
        vector[0] = format!("{}{}", vector[0], vector[0]);
        let invalid_value = Value::String(vector[0].clone());
        assert!(matches!(
            classifier.predict_vector(vector).await,
            Err(PredictError::Invalid(_))
        ));
        let short = FX.predictions[0].vector[1..].to_vec();
        assert!(matches!(
            classifier.predict_vector(short).await,
            Err(PredictError::Invalid(_))
        ));
        for (key, value) in [
            (Head::Risk.as_str(), Value::String(String::new())),
            (features::columns().next().unwrap(), invalid_value),
        ] {
            let facts = Map::from_iter([(key.to_owned(), value)]);
            assert!(matches!(
                classifier.predict(&facts).await,
                Err(PredictError::Invalid(_))
            ));
        }
        let expected = &FX.predictions[0];
        let got = classifier
            .predict_vector(expected.vector.clone())
            .await
            .unwrap();
        let facts: Map<String, Value> = features::columns()
            .zip(&expected.vector)
            .map(|(name, value)| (name.to_owned(), Value::String(value.clone())))
            .collect();
        assert_eq!(classifier.predict(&facts).await.unwrap(), got);
    }

    #[tokio::test]
    async fn a_slow_worker_times_out_and_a_full_queue_is_refused() {
        let (open, gate) = mpsc::channel();
        let mut scorer = FakeScorer::new();
        let (_tmp, bundle) = synthetic();
        // Let the golden check through, then hold every prediction at the gate.
        for _ in 0..Head::ALL.len() {
            open.send(()).unwrap();
        }
        scorer.gate = Some(gate);
        let classifier =
            Arc::new(Classifier::spawn(bundle, &settings(), move |_| Ok(scorer)).unwrap());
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
        let refused = Classifier::spawn(synthetic().1, &settings(), |_| {
            Err::<FakeScorer, _>(LoadError::Library(String::from("absent")))
        });
        assert!(matches!(refused, Err(LoadError::Library(_))));
    }

    /// Without the library the classifier is unavailable, naming the script that downloads
    /// it; the bundle is still staged and verified.
    #[test]
    fn a_start_without_the_library_is_unavailable_and_names_the_fetch_script() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = crate::config::Settings::defaults().classifier().clone();
        let result = super::start(&settings, tmp.path(), &tmp.path().join("absent"));
        let Err(error @ LoadError::Library(_)) = result else {
            panic!("{result:?}");
        };
        assert!(
            error.to_string().contains(&CONTRACT.fetch.script),
            "{error}"
        );
        let staged = bundle::staged_dir(&settings.bundle_dir(tmp.path()));
        bundle::verify(&staged, settings.max_file_bytes).unwrap();
    }

    /// Flags, clears and abstentions reach the decision table's terms; a label counts only
    /// when its head resolved it.
    #[tokio::test]
    async fn predictions_reach_the_join_in_the_tables_terms() {
        let classifier = start(FakeScorer::new()).unwrap();
        for expected in &FX.predictions {
            let got = classifier
                .predict_vector(expected.vector.clone())
                .await
                .unwrap();
            let verified = verified(&expected.vector);
            let prediction = got.prediction(verified);
            assert_eq!(prediction.verified, verified);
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
}
