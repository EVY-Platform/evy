//! Local permission classification: four independent CatBoost heads (access, action, risk and
//! subject category) over verified, pre-execution facts. A prediction never grants anything: the
//! host combines it with the owner's request and grants in [`super::policy`].
//!
//! [`features`] projects facts onto the ordered vector the models were trained on, using the same
//! contract as `training/permissions/features.py`, so Python and Rust encode identically.
//! [`bundle`] verifies an exported bundle against the compiled-in contracts before anything is
//! loaded. With the `permission-catboost` feature, `native` binds the pinned CatBoost model
//! library at runtime; without it [`Classifier::load`] reports [`LoadError::Unavailable`] and
//! `shadow` behaves as `off`.
//!
//! One worker thread owns every native handle for its whole life: the models are created on it
//! from the checked bytes, the golden vectors of the bundle are scored on it before it accepts
//! work (a drift beyond the contract's tolerance, or any decision that differs from Python's,
//! blocks activation), and it answers one bounded queue. A caller waits at most the configured
//! timeout, queueing included; a full queue is refused at once and a reply nobody waits for any
//! more is never computed. Raw multiclass scores become probabilities through a numerically
//! stable softmax in the class order the bundle recorded, and each head then resolves a label or
//! abstains exactly as `training/permissions/evaluate.py` does.

pub(crate) mod bundle;
pub(crate) mod features;
#[cfg(feature = "permission-catboost")]
mod native;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use crate::config::{ClassifierMode, ClassifierSettings};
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
    pub(crate) const ALL: [Head; 4] = [Head::Access, Head::Action, Head::Risk, Head::Category];

    /// The head's name in the contracts and the bundle.
    pub(crate) fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(Head, &'static str); 4]> =
            LazyLock::new(|| crate::contracts::wire_names(Head::ALL));
        NAMES
            .iter()
            .find(|(h, _)| *h == self)
            .map(|(_, name)| *name)
            .unwrap_or_default()
    }

    /// Position in [`Head::ALL`].
    pub(crate) fn index(self) -> usize {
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
    /// Built without the `permission-catboost` feature.
    Unavailable,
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
    /// A golden vector drifted beyond the contract's tolerance.
    Parity {
        head: Head,
        drift: f64,
    },
    /// A golden vector within tolerance still resolved differently from Python.
    Decision {
        head: Head,
        id: String,
    },
    Worker(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Unavailable => {
                f.write_str("this build has no permission classifier (permission-catboost)")
            }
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
                write!(f, "the {head} head drifts {drift:e} from Python")
            }
            LoadError::Decision { head, id } => {
                write!(f, "the {head} head decides {id} differently from Python")
            }
            LoadError::Worker(e) => write!(f, "classifier worker: {e}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Why one prediction has no result. The caller carries on with the rules alone.
#[derive(Debug, PartialEq)]
pub(crate) enum PredictError {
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
pub(crate) enum Abstention {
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
pub(crate) enum Decision {
    /// The head's positive class (sensitive access, consequential action, high risk).
    Flag,
    /// Resolved without flagging.
    Clear,
    Abstain(Abstention),
}

/// One head's probabilities and decision.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeadPrediction {
    /// Recorded class order.
    pub classes: Vec<String>,
    pub probabilities: Vec<f64>,
    /// The most probable class (the first of equals).
    pub top: String,
    /// Its lead over the runner-up.
    pub margin: f64,
    /// The label `evaluate.py` resolves: the flagged class at or above the threshold, else the
    /// top class. `None` when it abstains for a reason other than being shadow only.
    pub label: Option<String>,
    pub decision: Decision,
}

/// The four heads' answers for one operation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Predictions {
    pub access: HeadPrediction,
    pub action: HeadPrediction,
    pub risk: HeadPrediction,
    pub category: HeadPrediction,
}

impl Predictions {
    fn new(policies: &[HeadPolicy], scores: Vec<Vec<f64>>, evidence_verified: bool) -> Self {
        let mut heads = policies
            .iter()
            .zip(scores)
            .map(|(policy, probabilities)| decide(policy, probabilities, evidence_verified));
        let mut next = || heads.next().expect("one prediction per head");
        Predictions {
            access: next(),
            action: next(),
            risk: next(),
            category: next(),
        }
    }

    pub(crate) fn head(&self, head: Head) -> &HeadPrediction {
        match head {
            Head::Access => &self.access,
            Head::Action => &self.action,
            Head::Risk => &self.risk,
            Head::Category => &self.category,
        }
    }
}

/// Numerically stable softmax: the largest score is subtracted before exponentiating.
pub(crate) fn softmax(raw: &[f64]) -> Vec<f64> {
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
pub(crate) fn decide(
    policy: &HeadPolicy,
    probabilities: Vec<f64>,
    evidence_verified: bool,
) -> HeadPrediction {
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

/// Largest absolute drift from Python per head over the bundle's golden vectors.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParityReport {
    pub vectors: usize,
    /// In [`Head::ALL`] order.
    pub max_drift: Vec<f64>,
}

impl ParityReport {
    pub(crate) fn drift(&self, head: Head) -> f64 {
        self.max_drift[head.index()]
    }
}

/// Score every golden vector; any drift beyond tolerance or changed decision is refused.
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
            let python = decide(policy, theirs.to_vec(), verified);
            if (mine.label, mine.decision) != (python.label, python.decision) {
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

type Reply = Result<Vec<Vec<f64>>, String>;

struct Job {
    vector: Vec<String>,
    reply: oneshot::Sender<Reply>,
}

/// A loaded, parity-checked classifier. Cheap to share behind an `Arc`; dropping it stops the
/// worker once its current prediction ends.
#[derive(Debug)]
pub(crate) struct Classifier {
    jobs: mpsc::SyncSender<Job>,
    timeout: Duration,
    policies: Arc<Vec<HeadPolicy>>,
    parity: ParityReport,
}

impl Classifier {
    /// Verify the configured bundle, load the native library and models on a new worker and
    /// check parity. Blocking: call it from `spawn_blocking` or a startup thread.
    pub(crate) fn load(settings: &ClassifierSettings, data_dir: &Path) -> Result<Self, LoadError> {
        #[cfg(feature = "permission-catboost")]
        {
            let bundle = bundle::verify(&settings.bundle_dir(data_dir), settings.max_file_bytes)?;
            let library = settings.library_path(data_dir);
            Self::spawn(bundle, settings, move |bundle| {
                native::Models::load(&library, bundle)
            })
        }
        #[cfg(not(feature = "permission-catboost"))]
        {
            let _ = (settings, data_dir);
            Err(LoadError::Unavailable)
        }
    }

    /// Start the worker: `factory` builds the scorer on it from the verified bundle, and the
    /// golden vectors are checked before the first request is accepted.
    fn spawn<S, F>(
        mut bundle: VerifiedBundle,
        settings: &ClassifierSettings,
        factory: F,
    ) -> Result<Self, LoadError>
    where
        S: Scorer,
        F: FnOnce(&VerifiedBundle) -> Result<S, LoadError> + Send + 'static,
    {
        let (jobs, queue) = mpsc::sync_channel::<Job>(settings.queue);
        let (ready, started) = mpsc::channel();
        let policies = Arc::new(bundle.policies.clone());
        let worker_policies = Arc::clone(&policies);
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
                // The models are loaded: their bytes are no longer needed.
                bundle.models = Vec::new();
                let report = check_parity(&mut scorer, &worker_policies, &bundle.golden);
                drop(bundle);
                let ok = report.is_ok();
                let _ = ready.send(report);
                if !ok {
                    return;
                }
                while let Ok(job) = queue.recv() {
                    if job.reply.is_closed() {
                        continue; // cancelled or timed out while queued
                    }
                    let batch = std::slice::from_ref(&job.vector);
                    let reply = worker_policies
                        .iter()
                        .map(|policy| {
                            probabilities(&mut scorer, policy, batch)
                                .map(|mut rows| rows.pop().unwrap_or_default())
                        })
                        .collect();
                    let _ = job.reply.send(reply);
                }
            })
            .map_err(|e| LoadError::Worker(e.to_string()))?;
        let parity = started
            .recv()
            .map_err(|_| LoadError::Worker(String::from("stopped while starting")))??;
        Ok(Classifier {
            jobs,
            timeout: settings.timeout,
            policies,
            parity,
        })
    }

    /// How closely the native scores matched Python on the bundle's golden vectors.
    pub(crate) fn parity(&self) -> &ParityReport {
        &self.parity
    }

    /// Encode verified facts and predict. Facts outside the contract are refused.
    pub(crate) async fn predict(
        &self,
        facts: &Map<String, Value>,
    ) -> Result<Predictions, PredictError> {
        let vector =
            features::encode(facts).map_err(|e| PredictError::Invalid(format!("{e:#}")))?;
        self.predict_vector(vector).await
    }

    /// Predict an already projected vector, checked against the contract first.
    pub(crate) async fn predict_vector(
        &self,
        vector: Vec<String>,
    ) -> Result<Predictions, PredictError> {
        bundle::check_vector(&vector).map_err(|e| PredictError::Invalid(e.to_string()))?;
        let verified = vector[CONTRACT.evidence_index()] == CONTRACT.evidence.verified;
        let (reply, answer) = oneshot::channel();
        self.jobs
            .try_send(Job { vector, reply })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => PredictError::Busy,
                mpsc::TrySendError::Disconnected(_) => PredictError::Stopped,
            })?;
        let scores = tokio::time::timeout(self.timeout, answer)
            .await
            .map_err(|_| PredictError::Timeout)?
            .map_err(|_| PredictError::Stopped)?
            .map_err(PredictError::Scoring)?;
        Ok(Predictions::new(&self.policies, scores, verified))
    }
}

/// The classifier as configured at startup.
#[derive(Debug)]
pub(crate) enum Startup {
    Off,
    Shadow(Classifier),
    /// `shadow` was asked for but could not start: the host behaves as `off`.
    Unavailable(LoadError),
}

impl Startup {
    /// Start the configured mode. Never fails: an unavailable classifier is reported for the
    /// log and leaves the rules alone. Blocking, like [`Classifier::load`].
    pub(crate) fn start(settings: &ClassifierSettings, data_dir: &Path) -> Self {
        match settings.mode {
            ClassifierMode::Off => Startup::Off,
            ClassifierMode::Shadow => match Classifier::load(settings, data_dir) {
                Ok(classifier) => Startup::Shadow(classifier),
                Err(e) => Startup::Unavailable(e),
            },
        }
    }

    pub(crate) fn classifier(&self) -> Option<&Classifier> {
        match self {
            Startup::Shadow(classifier) => Some(classifier),
            Startup::Off | Startup::Unavailable(_) => None,
        }
    }

    /// One line for the host log.
    pub(crate) fn log_line(&self) -> String {
        match self {
            Startup::Off => String::from("permission classifier off"),
            Startup::Shadow(c) => format!(
                "permission classifier in shadow mode ({} golden vectors, max drift {:?})",
                c.parity.vectors, c.parity.max_drift
            ),
            Startup::Unavailable(e) => {
                format!("permission classifier unavailable, behaving as off: {e}")
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::LazyLock;

    use super::bundle::tests::{Kind, write_synthetic};
    use super::*;

    /// `config/fixtures/host/classifier.json`: a synthetic bundle, the mismatches it must
    /// refuse, and decisions computed by `training/permissions/evaluate.py`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Fixture {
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
    pub(crate) struct Mutation {
        pub why: String,
        pub error: Kind,
        pub edits: Vec<Edit>,
    }

    #[derive(Deserialize)]
    #[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
    pub(crate) enum Edit {
        Set { path: String, value: Value },
        Remove { path: String },
    }

    impl Edit {
        pub(crate) fn apply(&self, document: &mut Value) {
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
    pub(crate) struct Expected {
        pub vector: Vec<String>,
        pub labels: std::collections::BTreeMap<String, Option<String>>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct DecisionCase {
        pub why: String,
        pub head: Head,
        pub probabilities: Vec<f64>,
        pub evidence: String,
        /// `None`: Python abstains.
        pub label: Option<String>,
    }

    pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/classifier.json"
        ))
        .unwrap()
    });

    /// The fixture's accepted settings.
    pub(crate) fn settings() -> ClassifierSettings {
        serde_json::from_value(FX.settings["valid"].clone()).unwrap()
    }

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// The exported candidate: `EVY_TEST_PERMISSION_BUNDLE`, else the default artifacts path.
    /// `None` (with a note) when neither exists, so a clean checkout still passes.
    pub(crate) fn real_bundle() -> Option<PathBuf> {
        let dir = std::env::var_os("EVY_TEST_PERMISSION_BUNDLE")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo().join("training/permissions/artifacts/candidate/bundle"));
        if dir.join(&CONTRACT.manifest).is_file() {
            Some(dir)
        } else {
            eprintln!(
                "skipped: no permission bundle at {} (set EVY_TEST_PERMISSION_BUNDLE or run \
                 training/permissions/export.py)",
                dir.display()
            );
            None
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
    fn decisions_match_python_at_every_boundary() {
        let (_tmp, bundle) = synthetic();
        for case in &FX.decisions {
            let policy = policy(&bundle, case.head);
            let verified = case.evidence == CONTRACT.evidence.verified;
            let got = decide(policy, case.probabilities.clone(), verified);
            assert_eq!(got.label, case.label, "{}", case.why);
            let expected = match (&case.label, policy.mode) {
                (None, _) => None,
                (Some(_), Mode::ShadowOnly) => Some(Decision::Abstain(Abstention::ShadowOnly)),
                (Some(label), Mode::Threshold) => Some(
                    if policy.positive.map(|i| &policy.classes[i]) == Some(label) {
                        Decision::Flag
                    } else {
                        Decision::Clear
                    },
                ),
            };
            match expected {
                Some(decision) => assert_eq!(got.decision, decision, "{}", case.why),
                None => assert!(matches!(got.decision, Decision::Abstain(_)), "{}", case.why),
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
    async fn worker_answers_in_recorded_order_and_resolves_like_python() {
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
            // Category is shadow only in the fixture: it never decides.
            assert!(matches!(got.category.decision, Decision::Abstain(_)));
        }
    }

    #[tokio::test]
    async fn unknown_values_and_leaked_keys_are_refused_before_scoring() {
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
        let mut facts = Map::new();
        facts.insert(Head::Risk.as_str().to_owned(), Value::String(String::new()));
        assert!(matches!(
            classifier.predict(&facts).await,
            Err(PredictError::Invalid(_))
        ));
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

    #[test]
    fn off_never_touches_the_bundle() {
        let mut settings = settings();
        settings.mode = ClassifierMode::Off;
        let tmp = tempfile::tempdir().unwrap();
        let startup = Startup::start(&settings, &tmp.path().join("absent"));
        assert!(matches!(startup, Startup::Off));
        assert!(startup.classifier().is_none());
    }

    #[test]
    fn shadow_without_a_bundle_behaves_as_off() {
        let tmp = tempfile::tempdir().unwrap();
        let startup = Startup::start(&settings(), tmp.path());
        assert!(matches!(startup, Startup::Unavailable(_)));
        assert!(startup.classifier().is_none());
        assert!(!startup.log_line().is_empty());
    }

    #[cfg(not(feature = "permission-catboost"))]
    #[test]
    fn default_build_reports_the_classifier_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        write_synthetic(&tmp.path().join(&settings().bundle), |_| {});
        assert!(matches!(
            Classifier::load(&settings(), tmp.path()),
            Err(LoadError::Unavailable)
        ));
    }
}
