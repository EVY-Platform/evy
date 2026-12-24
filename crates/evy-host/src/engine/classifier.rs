//! Four `CatBoost` heads for access, action, risk and category, scoring every native operation.
//!
//! [`projection`] turns the facts the host verified into the inputs. [`bundle`] checks the packaged
//! export, which the host embeds, before a worker loads the model bytes with the pinned native
//! library ([`native`]). The worker owns all native handles. At start it checks its scores of the
//! golden vectors against the export, and that both give the same decisions: even drift within
//! tolerance can change one. The training scripts use the same rules through [`reference`].
//!
//! Each prediction is turned into the decision table's terms ([`policy::Prediction`]) and
//! joined with the table's answer by [`policy::join`]: it can add a check, never remove one.
//!
//! The classifier is a required part, but nothing enforces that yet: today, when it cannot start,
//! the engine only reports it and decides every step without it
//! (`docs/plans/2026-12-16-mandatory-permission-checks.md` changes that). A prediction that fails
//! leaves that one step to the table's answer.

mod bundle;
mod features;
mod native;
pub(crate) mod projection;
pub mod reference;
#[cfg(test)]
#[path = "classifier/tests/replay.rs"]
mod replay;

#[cfg(test)]
pub(super) fn force_contracts() {
    std::sync::LazyLock::force(&CONTRACT);
    std::sync::LazyLock::force(&features::PERMISSION_FEATURES);
    projection::force_contracts();
}

use std::fmt;
use std::path::Path;
#[cfg(any(test, feature = "test-support"))]
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;

use super::policy::{self, Category, Opinion};
use crate::channel;
use crate::config::defaults::ClassifierSettings;
use crate::engine::policy::table::Risk;
use bundle::{CONTRACT, Golden, HeadPolicy, Mode, VerifiedBundle};

crate::contracts::wire_enum! {
    /// The four heads, in bundle order.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub(crate) enum Head {
        Access => "access",
        Action => "action",
        Risk => "risk",
        Category => "category",
    }
}

impl Head {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Contract {
    Features,
    Policy,
}

/// Why the classifier is not active. Every variant blocks activation; none affects the rules.
#[derive(Debug)]
pub(crate) enum LoadError {
    /// The bundle has no file of this name.
    Missing(String),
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
            LoadError::Missing(name) => write!(f, "the bundle has no {name}"),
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
    Stopped,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    /// The head's positive class (sensitive access, consequential action, high risk).
    Flag,
    Clear,
    Abstain(Abstention),
}

#[derive(Clone, Debug, PartialEq)]
struct HeadPrediction {
    pub probabilities: Vec<f64>,
    /// The resolved label: the flagged class at or above the threshold, else the top class. `None` when the head abstains for a reason other than being shadow only.
    /// A shadow-only head keeps this label and still abstains.
    pub label: Option<String>,
    pub decision: Decision,
}

#[derive(Clone, Debug, PartialEq)]
struct Predictions {
    pub access: HeadPrediction,
    pub action: HeadPrediction,
    pub risk: HeadPrediction,
    pub category: HeadPrediction,
    /// The adapter verified the operation's target and effect (the evidence input).
    pub verified: bool,
}

impl Predictions {
    fn score(
        scorer: &mut dyn Scorer,
        policies: &[HeadPolicy],
        vector: Vec<String>,
    ) -> Result<Self, String> {
        let verified = verified(&vector);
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
            verified,
        })
    }

    fn prediction(&self) -> policy::Prediction {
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
            verified: self.verified,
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

/// Whether two margins are within the contract's tolerance of each other, relative to the
/// larger or absolute, whichever allows more.
fn is_close(a: f64, b: f64) -> bool {
    let t = &CONTRACT.margin_tolerance;
    (a - b).abs() <= f64::max(t.relative * f64::max(a.abs(), b.abs()), t.absolute)
}

/// The winning class and its lead over the runner-up. Equal probabilities keep class order.
fn lead(p: &[f64]) -> (usize, f64) {
    let mut order: Vec<usize> = (0..p.len()).collect();
    order.sort_by(|&a, &b| p[b].partial_cmp(&p[a]).unwrap_or(std::cmp::Ordering::Equal));
    let top = order.first().copied().unwrap_or_default();
    let best = p.get(top).copied().unwrap_or(f64::NAN);
    let second = order.get(1).map_or_default(|&i| p[i]);
    (top, best - second)
}

/// Resolve one head: abstain on scores, evidence or a margin that cannot be trusted, else flag
/// the positive class at its threshold or keep the winner. A shadow-only head then abstains.
fn decide(policy: &HeadPolicy, probabilities: Vec<f64>, evidence_verified: bool) -> HeadPrediction {
    resolve_head(policy, probabilities, evidence_verified).0
}

/// Keep the raw winner and margin separate from the label selected by the threshold.
fn resolve_head(
    policy: &HeadPolicy,
    probabilities: Vec<f64>,
    evidence_verified: bool,
) -> (HeadPrediction, usize, f64) {
    let p = &probabilities;
    let (top, margin) = lead(p);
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
    let prediction = HeadPrediction {
        label: resolved.map(|i| policy.classes[i].clone()),
        probabilities,
        decision,
    };
    (prediction, top, margin)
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
/// resolved here, so a decision that moves is refused too.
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
    /// Load the native `library` and the verified `bundle`'s models on a new worker and check
    /// parity. Blocking: call it from `spawn_blocking` or a startup thread.
    fn load(
        settings: &ClassifierSettings,
        bundle: VerifiedBundle,
        library: &Path,
    ) -> Result<Self, LoadError> {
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
                        ready.send(Err(e)).expect("spawn waits for the report");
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
                    channel::answer(
                        job.reply,
                        Predictions::score(&mut scorer, &policies, job.vector),
                    );
                }
            })
            .map_err(|e| LoadError::Worker(e.to_string()))?;
        let parity = started
            .recv()
            .map_err(|_disconnected| LoadError::Worker(String::from("stopped while starting")))??;
        Ok(Classifier {
            jobs,
            timeout: settings.timeout,
            parity,
        })
    }

    #[cfg(test)]
    fn parity(&self) -> &ParityReport {
        &self.parity
    }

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
            .map_err(|_elapsed| PredictError::Timeout)?
            .map_err(|_dropped| PredictError::Stopped)?
            .map_err(PredictError::Scoring)
    }
}

/// Verify the packaged bundle, load the pinned library for this platform from `library_dir` and
/// check parity with the golden vectors. Blocking: the engine calls it on a blocking thread at
/// every start.
pub(crate) fn start(
    settings: &ClassifierSettings,
    library_dir: &Path,
) -> Result<Classifier, LoadError> {
    let bundle = bundle::embedded()?;
    let library = library_dir.join(&CONTRACT.this_library()?.file);
    Classifier::load(settings, bundle, &library).map_err(|e| match e {
        LoadError::Library(reason) if !library.exists() => {
            LoadError::Library(format!("{reason}; {} downloads it", CONTRACT.fetch.script))
        }
        other => other,
    })
}

#[async_trait]
pub(crate) trait Score: Send + Sync {
    /// An error is the reason there is no prediction, for the log only.
    async fn score(&self, vector: Vec<String>) -> Result<policy::Prediction, String>;
}

#[async_trait]
impl Score for Classifier {
    async fn score(&self, vector: Vec<String>) -> Result<policy::Prediction, String> {
        let predictions = self
            .predict_vector(vector)
            .await
            .map_err(|e| e.to_string())?;
        Ok(predictions.prediction())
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
#[cfg(feature = "test-support")]
pub fn fetched_library_dir(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| root.join(&CONTRACT.fetch.target), PathBuf::from);
    target.join(&CONTRACT.fetch.dir)
}

#[cfg(test)]
mod tests;
