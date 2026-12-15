//! The exported model bundle (`training/permissions/export.py`) and the classifier contract.
//!
//! Verification needs no native code, so it runs (and is tested) in every build. A bundle is
//! accepted only when everything it records agrees with what this host was compiled with: the
//! feature and policy contract versions and digests, the feature names and order, each head's
//! classes (the recorded order is the order the model scores in), its calibrated policy and the
//! digest of that policy, and each model file's digest. Any disagreement is a specific
//! [`LoadError`] and blocks activation. Model bytes are read once, bounded, and handed to the
//! worker that owns the native handles.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use data_encoding::HEXLOWER;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{Contract, Head, LoadError, features};
use crate::config::Os;
use crate::contracts::{FeatureKind, PERMISSION_FEATURES, PERMISSIONS, wire_name};

/// `config/contracts/permission-classifier.json`.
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
/// one flags, and the tolerances shared with `training/permissions/calibrate.py`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClassifierContract {
    /// The CatBoost release the bundle and the libraries come from.
    pub catboost_version: String,
    /// Native libraries accepted, one per platform, by digest. Any other file is refused before
    /// it is loaded.
    pub libraries: Vec<PinnedLibrary>,
    /// How a developer or CI machine gets the library for its platform.
    pub fetch: Fetch,
    /// File name of the bundle manifest.
    pub manifest: String,
    /// SHA-256 of the manifest of the approved bundle in `config/classifier/bundle/`, which the
    /// host embeds. The manifest pins every model, threshold and margin in it.
    pub manifest_sha256: String,
    /// How the embedded bundle is staged under the data directory.
    pub staging: Staging,
    /// Extension of each head's model file (`<head>.<extension>`).
    pub model_extension: String,
    /// Heads in bundle order, each with the class that flags a check (none for category).
    pub heads: Vec<HeadContract>,
    /// A class that never resolves anything when it wins.
    pub unknown_class: String,
    pub evidence: EvidenceContract,
    /// The CatBoost prediction type requested: raw scores, turned into probabilities here.
    pub prediction_type: String,
    pub class_info: ClassInfoContract,
    /// Largest absolute probability difference from Python accepted for a golden vector.
    pub parity_tolerance: f64,
    /// Probabilities whose sum is further than this from one are invalid scores.
    pub probability_sum_tolerance: f64,
    /// A top-two margin this close to the frozen margin is not a low margin.
    pub margin_tolerance: MarginTolerance,
}

/// One platform's CatBoost model library.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PinnedLibrary {
    /// The operating system it runs on.
    pub os: Os,
    /// Rust's names for the processors it runs on (`std::env::consts::ARCH`).
    pub arch: Vec<String>,
    /// The same platform as `uname` names it, for `scripts/fetch-classifier.sh`.
    pub uname: Uname,
    pub file: String,
    /// Where the file is published.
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

/// The staged bundle is `<bundle>-<first digest_chars of the manifest digest>`; a copy being
/// written starts with `temporary_prefix`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Staging {
    pub digest_chars: usize,
    pub temporary_prefix: String,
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

/// Python's `math.isclose` tolerances.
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
            self.manifest_sha256.len() == Sha256::output_size() * 2
                && self.staging.digest_chars > 0
                && self.staging.digest_chars <= self.manifest_sha256.len()
                && !self.staging.temporary_prefix.is_empty(),
            "the bundle needs a digest and a staging name"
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

    /// The contract entry of `head`.
    pub(super) fn head(&self, head: Head) -> &HeadContract {
        &self.heads[head.index()]
    }

    /// The library pinned for `os` on processor `arch`.
    pub(super) fn library(&self, os: Os, arch: &str) -> Option<&PinnedLibrary> {
        (self.libraries.iter()).find(|l| l.os == os && l.arch.iter().any(|a| a == arch))
    }

    /// The library pinned for the machine this runs on.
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

    /// Position of the evidence fact in the feature vector.
    pub(super) fn evidence_index(&self) -> usize {
        features::columns()
            .position(|name| name == self.evidence.field)
            .unwrap_or_default()
    }
}

/// How a head's decisions are used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    /// Calibrated: its decisions may be compared with the rules.
    Threshold,
    /// Probabilities only: every decision abstains.
    ShadowOnly,
}

/// `manifest.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    contracts: ContractRecords,
    features: Vec<ManifestFeature>,
    golden: Vec<Golden>,
    heads: Vec<ManifestHead>,
    policy_sha256: String,
    /// The frozen split the models were trained on. Training provenance only.
    #[allow(dead_code)]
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
    margin: Option<serde_json::Number>,
    mode: Mode,
    model_sha256: String,
    name: String,
    threshold: Option<serde_json::Number>,
}

/// An exported vector and the probabilities recorded for each head, in class order.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Golden {
    pub id: String,
    pub probabilities: BTreeMap<String, Vec<f64>>,
    #[allow(dead_code)] // which development split or fixture it came from
    pub source: String,
    pub vector: Vec<String>,
}

impl Golden {
    /// Exported probabilities for `head`, in recorded class order.
    pub(super) fn expected(&self, head: Head) -> &[f64] {
        self.probabilities
            .get(head.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

/// One head's calibrated policy, checked against the contracts.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct HeadPolicy {
    pub head: Head,
    /// The order the model scores classes in (CatBoost's `classes_`).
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

/// A bundle whose every record agrees with this build.
#[derive(Debug)]
pub(super) struct VerifiedBundle {
    /// One per head, in [`Head::ALL`] order.
    pub policies: Vec<HeadPolicy>,
    pub golden: Vec<Golden>,
    /// Checked model bytes, one per head. Taken by the worker once loaded.
    pub models: Vec<Vec<u8>>,
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(bytes))
}

/// Read a whole file of at most `limit` bytes.
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, LoadError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(LoadError::Missing(path.to_owned()));
        }
        Err(e) => return Err(LoadError::Unreadable(path.to_owned(), e.to_string())),
    };
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| LoadError::Unreadable(path.to_owned(), e.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(LoadError::TooLarge(path.to_owned()));
    }
    Ok(bytes)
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

/// Verify the bundle in `dir`, reading no file larger than `max_file_bytes`.
pub(super) fn verify(dir: &Path, max_file_bytes: u64) -> Result<VerifiedBundle, LoadError> {
    let contract = &*CONTRACT;
    let text = read_bounded(&dir.join(&contract.manifest), max_file_bytes)?;
    let manifest: Manifest =
        serde_json::from_slice(&text).map_err(|e| LoadError::Malformed(e.to_string()))?;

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
        policies.push(policy(head, entry)?);
    }
    if policy_sha256(&manifest.heads) != manifest.policy_sha256 {
        return Err(LoadError::AlteredPolicy);
    }

    let mut models = Vec::with_capacity(Head::ALL.len());
    for (head, entry) in Head::ALL.into_iter().zip(&manifest.heads) {
        let path = model_path(dir, head);
        let bytes = read_bounded(&path, max_file_bytes)?;
        if sha256(&bytes) != entry.model_sha256 {
            return Err(LoadError::Checksum(head));
        }
        models.push(bytes);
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

/// The approved bundle of `config/classifier/bundle/`, compiled in: each file's name and bytes.
fn packaged() -> [(String, &'static [u8]); 5] {
    let model = |head: Head| {
        model_path(Path::new(""), head)
            .to_string_lossy()
            .into_owned()
    };
    [
        (
            CONTRACT.manifest.clone(),
            include_bytes!("../../../../../config/classifier/bundle/manifest.json"),
        ),
        (
            model(Head::Access),
            include_bytes!("../../../../../config/classifier/bundle/access.cbm"),
        ),
        (
            model(Head::Action),
            include_bytes!("../../../../../config/classifier/bundle/action.cbm"),
        ),
        (
            model(Head::Risk),
            include_bytes!("../../../../../config/classifier/bundle/risk.cbm"),
        ),
        (
            model(Head::Category),
            include_bytes!("../../../../../config/classifier/bundle/category.cbm"),
        ),
    ]
}

/// Where the packaged bundle is staged for `bundle` (the configured path in the data
/// directory): that path with the start of the pinned manifest digest appended.
pub(super) fn staged_dir(bundle: &Path) -> PathBuf {
    let short = &CONTRACT.manifest_sha256[..CONTRACT.staging.digest_chars];
    let name = bundle
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    bundle.with_file_name(format!("{name}-{short}"))
}

/// Write the packaged bundle beside `bundle`, by digest, unless an intact copy is already
/// there, and remove older copies. Like a runtime's gate, the folder appears whole or not at
/// all, and the owner may read it but not change it. Returns the staged folder.
///
/// The packaged manifest must be the pinned one; the staged copy must hold exactly the packaged
/// files, byte for byte, or it is written again.
pub(super) fn stage(bundle: &Path) -> Result<PathBuf, LoadError> {
    let files = packaged();
    if sha256(files[0].1) != CONTRACT.manifest_sha256 {
        return Err(LoadError::Malformed(
            "the packaged bundle is not the pinned one".into(),
        ));
    }
    let staged = staged_dir(bundle);
    let fail =
        |path: &Path, e: anyhow::Error| LoadError::Unreadable(path.to_owned(), format!("{e:#}"));
    let parent = staged.parent().map(Path::to_owned).unwrap_or_default();
    crate::config::create_private_dir(&parent).map_err(|e| fail(&parent, e))?;
    if staged.symlink_metadata().is_ok() && !intact(&staged, &files) {
        remove(&staged).map_err(|e| fail(&staged, e))?;
    }
    let name = bundle
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary_name = format!("{}{name}-", CONTRACT.staging.temporary_prefix);
    if staged.symlink_metadata().is_err() {
        let temporary = parent.join(format!("{temporary_name}{}", uuid::Uuid::new_v4().simple()));
        let written = write_all(&temporary, &files).and_then(|()| {
            std::fs::rename(&temporary, &staged)
                .map_err(|e| anyhow::anyhow!("staging {}: {e}", staged.display()))
        });
        if let Err(e) = written {
            let _ = remove(&temporary);
            return Err(fail(&staged, e));
        }
    }
    if !intact(&staged, &files) {
        return Err(LoadError::Malformed(format!(
            "{} does not hold the packaged bundle",
            staged.display()
        )));
    }
    // Older bundles, and copies an interrupted start left behind.
    let own = format!("{name}-");
    let entries = std::fs::read_dir(&parent).map_err(|e| fail(&parent, e.into()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if path != staged && (file.starts_with(&own) || file.starts_with(&temporary_name)) {
            remove(&path).map_err(|e| fail(&path, e))?;
        }
    }
    Ok(staged)
}

fn write_all(dir: &Path, files: &[(String, &[u8])]) -> anyhow::Result<()> {
    crate::config::create_private_dir(dir)?;
    for (name, bytes) in files {
        crate::runtime::write_atomic(&dir.join(name), bytes)?;
    }
    set_mode(dir, crate::contracts::FILES.sealed_dir_mode)
}

/// A real folder holding exactly the packaged files, as regular files with the packaged bytes.
fn intact(dir: &Path, files: &[(String, &[u8])]) -> bool {
    let is_dir = dir.symlink_metadata().is_ok_and(|m| m.is_dir());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let names: BTreeSet<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let wanted: BTreeSet<String> = files.iter().map(|(name, _)| name.clone()).collect();
    is_dir
        && names == wanted
        && files.iter().all(|(name, bytes)| {
            let path = dir.join(name);
            path.symlink_metadata().is_ok_and(|m| m.is_file())
                && std::fs::read(&path).is_ok_and(|found| found == *bytes)
        })
}

fn remove(path: &Path) -> anyhow::Result<()> {
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        set_mode(path, crate::contracts::FILES.private_dir_mode)?;
    }
    crate::runtime::install::remove_path(path)
}

fn set_mode(path: &Path, mode: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| anyhow::anyhow!("setting the mode of {}: {e}", path.display()))
}

/// `<dir>/<head>.<extension>`.
pub(super) fn model_path(dir: &Path, head: Head) -> PathBuf {
    dir.join(head.as_str())
        .with_extension(&CONTRACT.model_extension)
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

fn policy(head: Head, entry: &ManifestHead) -> Result<HeadPolicy, LoadError> {
    let invalid = |reason: &str| LoadError::Policy(head, reason.to_owned());
    let number = |value: &Option<serde_json::Number>| value.as_ref().and_then(|n| n.as_f64());
    let threshold = number(&entry.threshold);
    let margin = number(&entry.margin);
    // Only a head with a class to flag has a threshold; category is gated by its margin.
    let flags = CONTRACT.head(head).positive.is_some();
    if entry.mode == Mode::Threshold && ((flags && threshold.is_none()) || margin.is_none()) {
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
    if let Some(class) = entry
        .abstain_classes
        .iter()
        .find(|c| !entry.classes.contains(c))
    {
        return Err(invalid(&format!("cannot abstain on {class}")));
    }
    let contract = &*CONTRACT;
    let index = |name: &str| entry.classes.iter().position(|c| c == name);
    Ok(HeadPolicy {
        head,
        classes: entry.classes.clone(),
        mode: entry.mode,
        threshold,
        margin,
        abstain_classes: entry.abstain_classes.clone(),
        positive: contract.head(head).positive.as_deref().and_then(index),
        unknown: index(&contract.unknown_class),
    })
}

/// `export.policy_sha256`: the SHA-256 of the canonical JSON Python writes for the heads'
/// policies (`json.dumps(..., sort_keys=True, separators=(",", ":"))`).
fn policy_sha256(heads: &[ManifestHead]) -> String {
    let mut documents = BTreeMap::new();
    for head in heads {
        let strings = |items: &[String]| {
            let quoted: Vec<String> = items.iter().map(|s| python_string(s)).collect();
            format!("[{}]", quoted.join(","))
        };
        let number = |value: &Option<serde_json::Number>| match value {
            None => python_null(),
            Some(n) if n.is_f64() => python_float(n.as_f64().unwrap_or_default()),
            Some(n) => n.to_string(),
        };
        let mut fields = BTreeMap::new();
        fields.insert("abstain_classes", strings(&head.abstain_classes));
        fields.insert("classes", strings(&head.classes));
        fields.insert("margin", number(&head.margin));
        fields.insert("mode", python_string(&wire_name(&head.mode)));
        fields.insert("threshold", number(&head.threshold));
        documents.insert(head.name.clone(), object(&fields));
    }
    let document = object(&documents);
    sha256(document.as_bytes())
}

fn object<K: AsRef<str>>(fields: &BTreeMap<K, String>) -> String {
    let members: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("{}:{value}", python_string(key.as_ref())))
        .collect();
    format!("{{{}}}", members.join(","))
}

fn python_null() -> String {
    serde_json::Value::Null.to_string()
}

/// A string as Python's `json.dumps` writes it with its default `ensure_ascii`: printable
/// ASCII as is, everything else escaped (`\uXXXX`, surrogate pairs above the BMP).
fn python_string(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}

/// A float as Python's `repr` writes it: the shortest digits that read back exactly, positional
/// for decimal exponents from -4 to 15 (always with a fractional part), scientific otherwise
/// with a signed exponent of at least two digits.
fn python_float(value: f64) -> String {
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or_default();
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let body = if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        if point <= 0 {
            format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
        } else {
            let point = point as usize;
            if point >= digits.len() {
                format!("{digits}{}.0", "0".repeat(point - digits.len()))
            } else {
                format!("{}.{}", &digits[..point], &digits[point..])
            }
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        format!(
            "{first}{fraction}e{exponent_sign}{:02}",
            exponent.unsigned_abs()
        )
    };
    format!("{sign}{body}")
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::Value;

    use super::super::{Abstention, Decision, decide};
    use super::*;
    use crate::engine::classifier::tests::{FX, copy_bundle, real_bundle};

    /// Write the synthetic bundle of the fixture into `dir`, after `edit` changes its manifest.
    pub(in super::super) fn write_synthetic(dir: &Path, edit: impl FnOnce(&mut Value)) {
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
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(&CONTRACT.manifest),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        for head in Head::ALL {
            std::fs::write(model_path(dir, head), &FX.models[head.as_str()]).unwrap();
        }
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
        AlteredPolicy,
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
            LoadError::AlteredPolicy => Kind::AlteredPolicy,
            LoadError::Checksum(_) => Kind::Checksum,
            LoadError::UnknownValue(_) => Kind::UnknownValue,
            _ => return None,
        })
    }

    fn limit() -> u64 {
        crate::config::Settings::defaults()
            .classifier()
            .max_file_bytes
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
    fn synthetic_bundle_verifies_with_pythons_policy_digest() {
        let tmp = tempfile::tempdir().unwrap();
        write_synthetic(tmp.path(), |_| {});
        let bundle = verify(tmp.path(), limit()).unwrap();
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
            let tmp = tempfile::tempdir().unwrap();
            write_synthetic(tmp.path(), |manifest| {
                for edit in &mutation.edits {
                    edit.apply(manifest);
                }
            });
            let error = verify(tmp.path(), limit()).expect_err(&mutation.why);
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
    fn missing_or_oversized_files_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(
            verify(tmp.path(), limit()),
            Err(LoadError::Missing(_))
        ));
        write_synthetic(tmp.path(), |_| {});
        assert!(matches!(
            verify(tmp.path(), FX.tiny_file_bytes),
            Err(LoadError::TooLarge(_))
        ));
        std::fs::remove_file(model_path(tmp.path(), Head::Risk)).unwrap();
        assert!(matches!(
            verify(tmp.path(), limit()),
            Err(LoadError::Missing(path)) if path == model_path(tmp.path(), Head::Risk)
        ));
    }

    /// The tracked bundle is the approved one: it verifies, and its manifest has the pinned digest.
    #[test]
    fn tracked_bundle_verifies_and_matches_the_pinned_digest() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = root.join("config/classifier/bundle");
        let tracked = [
            "config/classifier/bundle/access.cbm",
            "config/classifier/bundle/action.cbm",
            "config/classifier/bundle/category.cbm",
            "config/classifier/bundle/manifest.json",
            "config/classifier/bundle/risk.cbm",
        ];
        let mut found: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().is_some_and(|name| name != ".DS_Store"))
            .collect();
        found.sort();
        let expected: Vec<_> = tracked.iter().map(|file| root.join(file)).collect();
        assert_eq!(
            found, expected,
            "the bundle holds the four heads and their manifest"
        );
        let verified = verify(&dir, limit()).unwrap();
        assert_eq!(verified.models.len(), Head::ALL.len());
        let manifest = std::fs::read(dir.join(&CONTRACT.manifest)).unwrap();
        assert_eq!(sha256(&manifest), CONTRACT.manifest_sha256);
        for policy in &verified.policies {
            assert_eq!(
                policy.mode,
                Mode::Threshold,
                "{} is calibrated",
                policy.head
            );
        }
    }

    /// The packaged bundle is the tracked one, staged by digest: a second start keeps the
    /// intact copy, a changed copy is written again, and older copies are removed.
    #[test]
    fn the_packaged_bundle_is_staged_by_digest_and_rewritten_when_changed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (name, bytes) in packaged() {
            let tracked = std::fs::read(root.join("config/classifier/bundle").join(&name)).unwrap();
            assert!(tracked == bytes, "{name} is the tracked file");
        }
        let tmp = tempfile::tempdir().unwrap();
        let bundle = tmp.path().join("classifier/bundle");
        let older = bundle.with_file_name("bundle-older");
        std::fs::create_dir_all(&older).unwrap();
        let staged = stage(&bundle).unwrap();
        assert_eq!(staged, staged_dir(&bundle));
        assert!(!older.exists(), "older copies are removed");
        assert!(
            staged
                .to_string_lossy()
                .ends_with(&CONTRACT.manifest_sha256[..CONTRACT.staging.digest_chars])
        );
        verify(&staged, limit()).unwrap();
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            staged.metadata().unwrap().permissions().mode() & 0o777
        };
        assert_eq!(mode, crate::contracts::FILES.sealed_dir_mode);
        assert_eq!(stage(&bundle).unwrap(), staged, "an intact copy is kept");

        // A changed model is noticed at the next start and written again.
        set_mode(&staged, crate::contracts::FILES.private_dir_mode).unwrap();
        let model = model_path(&staged, Head::Risk);
        let mut bytes = std::fs::read(&model).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&model, bytes).unwrap();
        assert!(verify(&staged, limit()).is_err());
        assert_eq!(stage(&bundle).unwrap(), staged);
        verify(&staged, limit()).unwrap();
    }

    /// Just below, at and just above each calibrated threshold, with the positive class not on
    /// top (so only the threshold can flag it) and on top (where it flags as the winner).
    #[test]
    fn exported_bundle_verifies_and_thresholds_hold_at_the_boundary() {
        let dir = real_bundle();
        let verified = verify(&dir, limit()).unwrap();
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

    /// A flipped model byte fails its digest check. The native library is not opened.
    #[test]
    fn classifier_refuses_a_bad_checksum() {
        let tmp = tempfile::tempdir().unwrap();
        copy_bundle(tmp.path());
        let path = model_path(tmp.path(), Head::Risk);
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        let result = verify(tmp.path(), limit());
        assert!(
            matches!(result, Err(LoadError::Checksum(Head::Risk))),
            "{result:?}"
        );
    }
}
