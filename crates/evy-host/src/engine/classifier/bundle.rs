//! The exported model bundle (`training/permissions/export.py`) and the classifier contract.
//!
//! Verification needs no native code, so it runs (and is tested) in every build. A bundle is
//! accepted only when everything it records agrees with what this host was compiled with: the
//! feature and policy contract versions and digests, the feature names and order, each head's
//! classes (the recorded order is the order the model scores in), its calibrated policy, and each
//! model file's digest. Any disagreement is a specific [`LoadError`] and blocks activation. The
//! host verifies the bundle compiled into it ([`embedded`]), whose manifest must also be the
//! pinned one, and hands the model bytes to the worker that owns the native handles. The pin is
//! what protects the thresholds and margins from being edited.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{Contract, Head, LoadError, features};
use crate::config::Os;
use crate::contracts::{FeatureKind, PERMISSION_FEATURES, PERMISSIONS};

pub(super) static CONTRACT: LazyLock<ClassifierContract> = LazyLock::new(|| {
    let name = "config/contracts/permission-classifier.json";
    let contract: ClassifierContract = crate::config::defaults::embedded(
        name,
        include_str!("../../../../../config/contracts/permission-classifier.json"),
    );
    contract
        .validate()
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    contract
});

/// Digests of the compiled-in contracts a bundle must have been exported against.
static FEATURES_SHA256: LazyLock<String> = LazyLock::new(|| {
    sha256(include_bytes!(
        "../../../../../config/contracts/permission-features.json"
    ))
});
static POLICY_SHA256: LazyLock<String> = LazyLock::new(|| {
    sha256(include_bytes!(
        "../../../../../config/contracts/permissions.json"
    ))
});

/// How the host runs the exported models: the pinned native library, the heads and what each
/// one flags, and the tolerances.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClassifierContract {
    pub catboost_version: String,
    /// Native libraries accepted, one per platform, by digest. Any other file is refused before
    /// it is loaded.
    pub libraries: Vec<PinnedLibrary>,
    pub fetch: Fetch,
    /// File name of the bundle manifest.
    pub manifest: String,
    /// SHA-256 of the manifest of the approved bundle in `config/classifier/bundle/`, which the
    /// host embeds. The manifest pins every model, threshold and margin in it.
    pub manifest_sha256: String,
    /// Extension of each head's model file (`<head>.<extension>`).
    pub model_extension: String,
    /// Heads in bundle order, each with the class that flags a check (none for category).
    pub heads: Vec<HeadContract>,
    /// A class that never resolves anything when it wins.
    pub unknown_class: String,
    pub evidence: EvidenceContract,
    /// The `CatBoost` prediction type requested: raw scores, turned into probabilities here.
    pub prediction_type: String,
    pub class_info: ClassInfoContract,
    /// Largest absolute probability difference from Python accepted for a golden vector.
    pub parity_tolerance: f64,
    /// Probabilities whose sum is further than this from one are invalid scores.
    pub probability_sum_tolerance: f64,
    /// A top-two margin this close to the frozen margin is not a low margin.
    pub margin_tolerance: MarginTolerance,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PinnedLibrary {
    pub os: Os,
    /// Rust's names for the processors it runs on (`std::env::consts::ARCH`).
    pub arch: Vec<String>,
    /// The same platform as `uname` names it, for `scripts/fetch-classifier.sh`.
    pub uname: Uname,
    pub file: String,
    pub source: String,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Uname {
    pub system: String,
    pub machines: Vec<String>,
}

/// `scripts/fetch-classifier.sh` and where it puts the library by default: `dir` in Cargo's
/// target directory (`CARGO_TARGET_DIR`, else `target` in the repository).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fetch {
    pub script: String,
    pub target: String,
    pub dir: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HeadContract {
    pub name: Head,
    /// The class a threshold flags.
    pub positive: Option<String>,
}

/// The fact whose value says whether the adapter verified the operation's effects.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EvidenceContract {
    pub field: String,
    pub verified: String,
}

/// Where a model records its class names.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClassInfoContract {
    /// Model info key holding a JSON object.
    pub key: String,
    /// The array of class names inside it.
    pub names: String,
}

/// How close two margins must be to count as equal.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MarginTolerance {
    pub relative: f64,
    pub absolute: f64,
}

impl ClassifierContract {
    fn validate(&self) -> Result<()> {
        let names: Vec<Head> = self.heads.iter().map(|h| h.name).collect();
        ensure!(names == Head::ALL, "heads must be listed in bundle order");
        for head in &self.heads {
            let classes = features::classes(head.name.as_str())
                .ok_or_else(|| anyhow::anyhow!("{} is not a feature contract target", head.name))?;
            if let Some(positive) = &head.positive {
                ensure!(
                    classes.contains(positive),
                    "{} cannot flag {positive}",
                    head.name
                );
            }
        }
        let evidence = PERMISSION_FEATURES
            .fields
            .iter()
            .find(|f| f.name == self.evidence.field)
            .ok_or_else(|| anyhow::anyhow!("no evidence field"))?;
        ensure!(
            evidence.values.contains(&self.evidence.verified),
            "the evidence field cannot say verified"
        );
        for library in &self.libraries {
            ensure!(
                library.sha256.len() == Sha256::output_size() * 2
                    && library.sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "{} needs a sha256 digest",
                library.file
            );
            ensure!(
                !library.arch.is_empty()
                    && !library.uname.system.is_empty()
                    && !library.uname.machines.is_empty()
                    && library.source.ends_with(&library.file),
                "{} needs its platform and where it is published",
                library.file
            );
        }
        for os in Os::ALL {
            let mut arches: Vec<&String> = (self.libraries.iter())
                .filter(|l| l.os == os)
                .flat_map(|l| &l.arch)
                .collect();
            let all = arches.len();
            arches.sort();
            arches.dedup();
            ensure!(
                all > 0 && arches.len() == all,
                "{} needs exactly one library per processor",
                os.as_str()
            );
        }
        ensure!(
            ![&self.fetch.script, &self.fetch.target, &self.fetch.dir]
                .iter()
                .any(|path| path.is_empty()),
            "the classifier library needs its fetch script and folder"
        );
        ensure!(
            self.manifest_sha256.len() == Sha256::output_size() * 2,
            "the bundle needs a digest"
        );
        for tolerance in [
            self.parity_tolerance,
            self.probability_sum_tolerance,
            self.margin_tolerance.relative,
            self.margin_tolerance.absolute,
        ] {
            ensure!(
                tolerance.is_finite() && tolerance > 0.0,
                "tolerances must be positive"
            );
        }
        Ok(())
    }

    pub(super) fn head(&self, head: Head) -> &HeadContract {
        &self.heads[head.index()]
    }

    pub(super) fn library(&self, os: Os, arch: &str) -> Option<&PinnedLibrary> {
        (self.libraries.iter()).find(|l| l.os == os && l.arch.iter().any(|a| a == arch))
    }

    pub(super) fn this_library(&self) -> Result<&PinnedLibrary, LoadError> {
        let os = Os::current().map_err(|e| LoadError::Library(e.to_string()))?;
        self.library(os, std::env::consts::ARCH).ok_or_else(|| {
            LoadError::Library(format!(
                "no CatBoost {} library is pinned for {} on {}",
                self.catboost_version,
                os.as_str(),
                std::env::consts::ARCH
            ))
        })
    }

    pub(super) fn evidence_index(&self) -> usize {
        features::columns()
            .position(|name| name == self.evidence.field)
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    /// Calibrated: its decisions may be compared with the rules.
    Threshold,
    /// Probabilities only: every decision abstains.
    ShadowOnly,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    contracts: ContractRecords,
    features: Vec<ManifestFeature>,
    golden: Vec<Golden>,
    heads: Vec<ManifestHead>,
    /// The frozen split the models were trained on. Training provenance only.
    #[allow(dead_code, reason = "training provenance, never read by the host")]
    split_manifest_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractRecords {
    features: ContractRecord,
    policy: ContractRecord,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractRecord {
    version: u32,
    sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFeature {
    name: String,
    #[serde(rename = "type")]
    kind: FeatureKind,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestHead {
    abstain_classes: Vec<String>,
    classes: Vec<String>,
    margin: Option<f64>,
    mode: Mode,
    model_sha256: String,
    name: String,
    threshold: Option<f64>,
}

/// An exported vector and the probabilities recorded for each head, in class order.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Golden {
    pub id: String,
    pub probabilities: BTreeMap<String, Vec<f64>>,
    #[allow(dead_code, reason = "which development split or fixture it came from")]
    pub source: String,
    pub vector: Vec<String>,
}

impl Golden {
    /// Exported probabilities for `head`, in recorded class order.
    pub(super) fn expected(&self, head: Head) -> &[f64] {
        self.probabilities
            .get(head.as_str())
            .map_or_default(Vec::as_slice)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HeadPolicy {
    pub head: Head,
    /// The order the model scores classes in (`CatBoost`'s `classes_`).
    pub classes: Vec<String>,
    pub mode: Mode,
    /// Flag when the positive class's probability is at least this.
    pub threshold: Option<f64>,
    /// Abstain when the top two classes are closer than this.
    pub margin: Option<f64>,
    /// Classes without calibration support: abstain when one wins.
    pub abstain_classes: Vec<String>,
    /// Index of the class a threshold flags.
    pub positive: Option<usize>,
    /// Index of the unknown class.
    pub unknown: Option<usize>,
}

#[derive(Debug)]
pub(super) struct VerifiedBundle {
    /// One per head, in [`Head::ALL`] order.
    pub policies: Vec<HeadPolicy>,
    pub golden: Vec<Golden>,
    /// Checked model bytes, one per head. Taken by the worker once loaded.
    pub models: Vec<Vec<u8>>,
}

pub(super) use crate::runtime::install::sha256_hex as sha256;

/// A bundle's files by name: the manifest and one model per head.
pub(super) type Files<B> = BTreeMap<String, B>;

fn file<'a, B: AsRef<[u8]>>(files: &'a Files<B>, name: &str) -> Result<&'a [u8], LoadError> {
    (files.get(name).map(AsRef::as_ref)).ok_or_else(|| LoadError::Missing(name.to_owned()))
}

/// A projected vector of the right width whose every value is in its field's vocabulary.
pub(super) fn check_vector(vector: &[String]) -> Result<(), LoadError> {
    let fields = &PERMISSION_FEATURES.fields;
    if vector.len() != fields.len() {
        return Err(LoadError::FeatureDimension {
            expected: fields.len(),
            found: vector.len(),
        });
    }
    for (field, value) in fields.iter().zip(vector) {
        if !field.values.contains(value) {
            return Err(LoadError::UnknownValue(field.name.clone()));
        }
    }
    Ok(())
}

pub(super) fn verify<B: AsRef<[u8]>>(files: &Files<B>) -> Result<VerifiedBundle, LoadError> {
    let text = file(files, &CONTRACT.manifest)?;
    let manifest: Manifest =
        serde_json::from_slice(text).map_err(|e| LoadError::Malformed(e.to_string()))?;

    let names: Vec<&str> = manifest.heads.iter().map(|h| h.name.as_str()).collect();
    let expected: Vec<&str> = Head::ALL.iter().map(|h| h.as_str()).collect();
    if names != expected {
        let mut sorted = names.clone();
        sorted.sort_unstable();
        let mut wanted = expected.clone();
        wanted.sort_unstable();
        return Err(if sorted == wanted {
            LoadError::SwappedHeads
        } else {
            LoadError::Malformed(format!("heads {names:?}, expected {expected:?}"))
        });
    }

    let records = &manifest.contracts;
    if records.features.version != PERMISSION_FEATURES.version
        || records.features.sha256 != *FEATURES_SHA256
    {
        return Err(LoadError::StaleContract(Contract::Features));
    }
    if records.policy.version != PERMISSIONS.policy_version
        || records.policy.sha256 != *POLICY_SHA256
    {
        return Err(LoadError::StaleContract(Contract::Policy));
    }

    let fields = &PERMISSION_FEATURES.fields;
    if manifest.features.len() != fields.len() {
        return Err(LoadError::FeatureDimension {
            expected: fields.len(),
            found: manifest.features.len(),
        });
    }
    for (position, (recorded, field)) in manifest.features.iter().zip(fields).enumerate() {
        if recorded.name != field.name || recorded.kind != field.kind {
            return Err(LoadError::FeatureOrder(position));
        }
    }

    let mut policies = Vec::with_capacity(Head::ALL.len());
    for (head, entry) in Head::ALL.into_iter().zip(&manifest.heads) {
        check_classes(head, &entry.classes)?;
        policies.push(policy(head, entry.calibration())?);
    }

    let mut models = Vec::with_capacity(Head::ALL.len());
    for (head, entry) in Head::ALL.into_iter().zip(&manifest.heads) {
        let bytes = file(files, &model_file(head))?;
        if sha256(bytes) != entry.model_sha256 {
            return Err(LoadError::Checksum(head));
        }
        models.push(bytes.to_vec());
    }

    if manifest.golden.is_empty() {
        return Err(LoadError::Malformed("no golden vectors".into()));
    }
    for golden in &manifest.golden {
        check_vector(&golden.vector)?;
        if golden.probabilities.len() != Head::ALL.len() {
            return Err(LoadError::Malformed(format!("golden {} heads", golden.id)));
        }
        for policy in &policies {
            if golden.expected(policy.head).len() != policy.classes.len() {
                return Err(LoadError::ClassOrder(policy.head));
            }
        }
    }

    Ok(VerifiedBundle {
        policies,
        golden: manifest.golden,
        models,
    })
}

/// The approved bundle of `config/classifier/bundle/`, compiled in.
fn packaged() -> Files<&'static [u8]> {
    Files::from([
        (
            CONTRACT.manifest.clone(),
            &include_bytes!("../../../../../config/classifier/bundle/manifest.json")[..],
        ),
        (
            model_file(Head::Access),
            include_bytes!("../../../../../config/classifier/bundle/access.cbm"),
        ),
        (
            model_file(Head::Action),
            include_bytes!("../../../../../config/classifier/bundle/action.cbm"),
        ),
        (
            model_file(Head::Risk),
            include_bytes!("../../../../../config/classifier/bundle/risk.cbm"),
        ),
        (
            model_file(Head::Category),
            include_bytes!("../../../../../config/classifier/bundle/category.cbm"),
        ),
    ])
}

/// The compiled-in bundle, verified: its manifest must be the pinned one.
pub(super) fn embedded() -> Result<VerifiedBundle, LoadError> {
    verify_pinned(&packaged())
}

/// Verify `files`, whose manifest must have the pinned digest: the manifest pins every model,
/// threshold and margin in it.
fn verify_pinned<B: AsRef<[u8]>>(files: &Files<B>) -> Result<VerifiedBundle, LoadError> {
    if sha256(file(files, &CONTRACT.manifest)?) != CONTRACT.manifest_sha256 {
        return Err(LoadError::Malformed(
            "the packaged bundle is not the pinned one".into(),
        ));
    }
    verify(files)
}

pub(super) fn model_file(head: Head) -> String {
    format!("{head}.{}", CONTRACT.model_extension)
}

/// The recorded classes of `head` are its contract classes, each once, in any order. Another
/// head's classes mean the heads were swapped.
pub(super) fn check_classes(head: Head, classes: &[String]) -> Result<(), LoadError> {
    let set = |classes: &[String]| classes.iter().cloned().collect::<BTreeSet<_>>();
    let recorded = set(classes);
    let contract = |h: Head| set(features::classes(h.as_str()).unwrap_or_default());
    if recorded.len() == classes.len() && recorded == contract(head) {
        return Ok(());
    }
    if Head::ALL
        .into_iter()
        .any(|other| other != head && recorded == contract(other))
    {
        return Err(LoadError::SwappedHeads);
    }
    Err(LoadError::ClassOrder(head))
}

/// What calibration froze for one head, as the manifest records it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Calibration {
    pub classes: Vec<String>,
    pub mode: Mode,
    pub threshold: Option<f64>,
    pub margin: Option<f64>,
    pub abstain_classes: Vec<String>,
}

impl ManifestHead {
    fn calibration(&self) -> Calibration {
        Calibration {
            classes: self.classes.clone(),
            mode: self.mode,
            threshold: self.threshold,
            margin: self.margin,
            abstain_classes: self.abstain_classes.clone(),
        }
    }
}

pub(super) fn policy(head: Head, entry: Calibration) -> Result<HeadPolicy, LoadError> {
    let invalid = |reason: &str| LoadError::Policy(head, reason.to_owned());
    let Calibration {
        classes,
        mode,
        threshold,
        margin,
        abstain_classes,
    } = entry;
    // Only a head with a class to flag has a threshold; category is gated by its margin.
    let flags = CONTRACT.head(head).positive.is_some();
    if mode == Mode::Threshold && ((flags && threshold.is_none()) || margin.is_none()) {
        return Err(invalid("a calibrated head needs a threshold and a margin"));
    }
    if !flags && threshold.is_some() {
        return Err(invalid("a head without a flagged class has no threshold"));
    }
    if threshold.is_some_and(|t| !(0.0..=1.0).contains(&t)) {
        return Err(invalid("the threshold is not a probability"));
    }
    if margin.is_some_and(|m| !(0.0..=1.0).contains(&m)) {
        return Err(invalid("the margin is not a probability difference"));
    }
    if let Some(class) = abstain_classes.iter().find(|c| !classes.contains(c)) {
        return Err(invalid(&format!("cannot abstain on {class}")));
    }
    let contract = &*CONTRACT;
    let index = |name: &str| classes.iter().position(|c| c == name);
    Ok(HeadPolicy {
        head,
        mode,
        threshold,
        margin,
        positive: contract.head(head).positive.as_deref().and_then(index),
        unknown: index(&contract.unknown_class),
        classes,
        abstain_classes,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::Value;

    use super::super::{Abstention, Decision, decide};
    use super::*;
    use crate::engine::classifier::tests::{FX, read_bundle, real_bundle, repo};

    /// The synthetic bundle of the fixture, after `edit` changes its manifest.
    pub(in super::super) fn synthetic(edit: impl FnOnce(&mut Value)) -> Files<Vec<u8>> {
        let mut manifest = FX.manifest.clone();
        manifest["contracts"] = serde_json::json!({
            "features": {"version": PERMISSION_FEATURES.version, "sha256": *FEATURES_SHA256},
            "policy": {"version": PERMISSIONS.policy_version, "sha256": *POLICY_SHA256},
        });
        // As export.py records them: name and type of each contract field, in order.
        let contract: Value = serde_json::from_str(include_str!(
            "../../../../../config/contracts/permission-features.json"
        ))
        .unwrap();
        let fields = contract["fields"].as_array().unwrap().iter();
        let keep = |field: &Value| {
            let mut entry = serde_json::Map::new();
            for key in ["name", "type"] {
                entry.insert(key.to_owned(), field[key].clone());
            }
            Value::Object(entry)
        };
        manifest["features"] = fields.map(keep).collect();
        edit(&mut manifest);
        let mut files = Files::from([(
            CONTRACT.manifest.clone(),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )]);
        for head in Head::ALL {
            files.insert(model_file(head), FX.models[head.as_str()].clone().into());
        }
        files
    }

    pub(in super::super) fn edit_manifest<B: AsRef<[u8]>>(
        files: &Files<B>,
        edit: impl FnOnce(&mut Value),
    ) -> Files<Vec<u8>> {
        let mut files: Files<Vec<u8>> = (files.iter())
            .map(|(name, bytes)| (name.clone(), bytes.as_ref().to_vec()))
            .collect();
        let manifest = files.get_mut(&CONTRACT.manifest).unwrap();
        let mut value: Value = serde_json::from_slice(manifest).unwrap();
        edit(&mut value);
        *manifest = serde_json::to_vec_pretty(&value).unwrap();
        files
    }

    /// The error a fixture mutation expects.
    #[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    pub(in super::super) enum Kind {
        Malformed,
        SwappedHeads,
        StaleFeatures,
        StalePolicy,
        FeatureDimension,
        FeatureOrder,
        ClassOrder,
        Policy,
        Checksum,
        UnknownValue,
    }

    fn kind(error: &LoadError) -> Option<Kind> {
        Some(match error {
            LoadError::Malformed(_) => Kind::Malformed,
            LoadError::SwappedHeads => Kind::SwappedHeads,
            LoadError::StaleContract(Contract::Features) => Kind::StaleFeatures,
            LoadError::StaleContract(Contract::Policy) => Kind::StalePolicy,
            LoadError::FeatureDimension { .. } => Kind::FeatureDimension,
            LoadError::FeatureOrder(_) => Kind::FeatureOrder,
            LoadError::ClassOrder(_) => Kind::ClassOrder,
            LoadError::Policy(..) => Kind::Policy,
            LoadError::Checksum(_) => Kind::Checksum,
            LoadError::UnknownValue(_) => Kind::UnknownValue,
            _ => return None,
        })
    }

    #[test]
    fn classifier_contract_is_valid_and_matches_training() {
        LazyLock::force(&CONTRACT);
        let experiment: Value = serde_json::from_str(include_str!(
            "../../../../../training/permissions/experiment.json"
        ))
        .unwrap();
        assert_eq!(
            experiment["probability_parity_tolerance"].as_f64(),
            Some(CONTRACT.parity_tolerance)
        );
    }

    #[test]
    fn synthetic_bundle_verifies() {
        let bundle = verify(&synthetic(|_| {})).unwrap();
        assert_eq!(bundle.models.len(), Head::ALL.len());
        assert_eq!(
            bundle.golden.len(),
            FX.manifest["golden"].as_array().unwrap().len()
        );
        for (head, policy) in Head::ALL.into_iter().zip(&bundle.policies) {
            assert_eq!(policy.head, head);
            assert_eq!(
                bundle.models[head.index()],
                FX.models[head.as_str()].as_bytes()
            );
        }
    }

    #[test]
    fn every_mismatch_blocks_activation_with_its_own_error() {
        for mutation in &FX.mutations {
            let files = synthetic(|manifest| {
                for edit in &mutation.edits {
                    edit.apply(manifest);
                }
            });
            let error = verify(&files).expect_err(&mutation.why);
            assert_eq!(
                kind(&error),
                Some(mutation.error),
                "{}: {error}",
                mutation.why
            );
            if let LoadError::FeatureDimension { expected, found } = error {
                let width = PERMISSION_FEATURES.fields.len();
                assert_eq!((expected, found), (width, width - 1), "{}", mutation.why);
            }
        }
    }

    #[test]
    fn missing_files_are_refused() {
        assert!(matches!(
            verify(&Files::<Vec<u8>>::new()),
            Err(LoadError::Missing(name)) if name == CONTRACT.manifest
        ));
        let mut files = synthetic(|_| {});
        files.remove(&model_file(Head::Risk));
        assert!(matches!(
            verify(&files),
            Err(LoadError::Missing(name)) if name == model_file(Head::Risk)
        ));
    }

    /// The compiled-in bundle is the tracked one (the four heads and their manifest, nothing
    /// else), verifies against the pin and is calibrated. A changed model, a changed manifest
    /// and a model whose recorded digest is wrong are each refused.
    #[test]
    fn the_embedded_bundle_is_the_tracked_one_and_any_change_is_refused() {
        let packaged = packaged();
        let tracked = read_bundle(&repo().join("config/classifier/bundle"));
        assert!(packaged.keys().eq(tracked.keys()));
        for (name, bytes) in &packaged {
            assert!(tracked[name] == *bytes, "{name} is the tracked file");
        }
        for policy in &embedded().unwrap().policies {
            assert_eq!(
                policy.mode,
                Mode::Threshold,
                "{} is calibrated",
                policy.head
            );
        }

        let mut changed: Files<Vec<u8>> = (packaged.iter())
            .map(|(name, bytes)| (name.clone(), bytes.to_vec()))
            .collect();
        changed.get_mut(&model_file(Head::Risk)).unwrap()[0] ^= 1;
        assert!(matches!(
            verify_pinned(&changed),
            Err(LoadError::Checksum(Head::Risk))
        ));

        let manifest = edit_manifest(&packaged, |m| {
            m["golden"].as_array_mut().unwrap().pop();
        });
        assert!(matches!(
            verify_pinned(&manifest),
            Err(LoadError::Malformed(_))
        ));

        let wrong = sha256(b"another model");
        let digest = edit_manifest(&packaged, |m| {
            m["heads"][Head::Risk.index()]["model_sha256"] = Value::String(wrong);
        });
        assert!(matches!(
            verify_pinned(&digest),
            Err(LoadError::Malformed(_))
        ));
        assert!(matches!(
            verify(&digest),
            Err(LoadError::Checksum(Head::Risk))
        ));
    }

    /// Just below, at and just above each calibrated threshold, with the positive class not on
    /// top (so only the threshold can flag it) and on top (where it flags as the winner).
    #[test]
    fn exported_bundle_verifies_and_thresholds_hold_at_the_boundary() {
        let verified = verify(&read_bundle(&real_bundle())).unwrap();
        assert!(!verified.golden.is_empty());
        for policy in &verified.policies {
            let (Some(threshold), Some(positive)) = (policy.threshold, policy.positive) else {
                continue;
            };
            let other = (0..policy.classes.len())
                .find(|&i| i != positive && Some(i) != policy.unknown)
                .unwrap();
            for (value, flagged) in [
                (threshold.next_down(), false),
                (threshold, true),
                (threshold.next_up(), true),
            ] {
                let mut p = vec![0.0; policy.classes.len()];
                p[positive] = value;
                p[other] = 1.0 - value;
                let got = decide(policy, p, true);
                let on_top = value > 1.0 - value;
                let expected = if flagged || on_top {
                    Decision::Flag
                } else {
                    Decision::Clear
                };
                if matches!(got.decision, Decision::Abstain(Abstention::LowMargin)) {
                    continue; // the two classes are too close to call either way
                }
                assert_eq!(got.decision, expected, "{} at {value:e}", policy.head);
            }
        }
    }
}
