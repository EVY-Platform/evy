//! The CatBoost 1.2.8 model library (`catboost/libs/model_interface/c_api.h`), bound by hand and
//! loaded at runtime from a configured path, so the binary links and starts without it.
//!
//! The file's digest must be one the classifier contract pins before it is opened. Only the
//! handful of calls the classifier needs are resolved. Every handle is created, used and deleted
//! on the classifier worker: [`Models`] holds raw pointers, so it is neither `Send` nor `Sync`
//! and the compiler keeps it on that thread. The library stays loaded for the life of the
//! process (the function pointers must never outlive it).

use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Read as _;
use std::path::Path;
use std::ptr::NonNull;

use sha2::{Digest, Sha256};

use super::bundle::{CONTRACT, HeadPolicy, VerifiedBundle, check_classes};
use super::{Head, LoadError, Scorer};

type Handle = *mut c_void;

/// `ModelCalcerCreate`.
type CreateFn = unsafe extern "C" fn() -> Handle;
/// `ModelCalcerDelete`.
type DeleteFn = unsafe extern "C" fn(Handle);
/// `GetErrorString`: the last error of this thread.
type ErrorFn = unsafe extern "C" fn() -> *const c_char;
/// `LoadFullModelFromBuffer`.
type LoadFn = unsafe extern "C" fn(Handle, *const c_void, usize) -> bool;
/// `GetFloatFeaturesCount`, `GetCatFeaturesCount`, `GetDimensionsCount`.
type CountFn = unsafe extern "C" fn(Handle) -> usize;
/// `SetPredictionTypeString`.
type PredictionTypeFn = unsafe extern "C" fn(Handle, *const c_char) -> bool;
/// `CalcModelPrediction`: float features, then categorical features as C strings.
type CalcFn = unsafe extern "C" fn(
    Handle,
    usize,
    *const *const f32,
    usize,
    *const *const *const c_char,
    usize,
    *mut f64,
    usize,
) -> bool;
/// `GetModelInfoValueSize`.
type InfoSizeFn = unsafe extern "C" fn(Handle, *const c_char, usize) -> usize;
/// `GetModelInfoValue`: points into the model; not NUL-terminated for certain.
type InfoFn = unsafe extern "C" fn(Handle, *const c_char, usize) -> *const c_char;

/// The resolved entry points.
struct Api {
    create: CreateFn,
    delete: DeleteFn,
    error: ErrorFn,
    load: LoadFn,
    float_count: CountFn,
    cat_count: CountFn,
    dimensions: CountFn,
    prediction_type: PredictionTypeFn,
    calc: CalcFn,
    info_size: InfoSizeFn,
    info: InfoFn,
}

/// SHA-256 of a file, streamed.
fn file_sha256(path: &Path) -> Result<String, LoadError> {
    let mut file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            LoadError::Library(format!("{} is missing", path.display()))
        }
        _ => LoadError::Library(format!("cannot read {}: {e}", path.display())),
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| LoadError::Library(format!("cannot read {}: {e}", path.display())))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn dl_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated string valid until the next dl call.
    let message = unsafe { libc::dlerror() };
    if message.is_null() {
        String::from("unknown dynamic loader error")
    } else {
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Resolve `name` as a function pointer of type `T`.
///
/// # Safety
/// `T` must be the `extern "C"` function type the library exports under `name`.
unsafe fn symbol<T: Copy>(library: *mut c_void, name: &CStr) -> Result<T, LoadError> {
    debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    let pointer = unsafe { libc::dlsym(library, name.as_ptr()) };
    if pointer.is_null() {
        return Err(LoadError::Library(format!(
            "no {} ({})",
            name.to_string_lossy(),
            dl_error()
        )));
    }
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&pointer) })
}

impl Api {
    /// Check the file against the pinned digests, then open it and resolve every entry point.
    fn open(path: &Path) -> Result<Api, LoadError> {
        let digest = file_sha256(path)?;
        if !CONTRACT.libraries.iter().any(|l| l.sha256 == digest) {
            return Err(LoadError::Library(format!(
                "{} is not a pinned CatBoost {} build (sha256 {digest})",
                path.display(),
                CONTRACT.catboost_version
            )));
        }
        let c_path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| LoadError::Library(format!("{} has a NUL byte", path.display())))?;
        // SAFETY: a checked path; the handle is kept for the process lifetime.
        let library = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if library.is_null() {
            return Err(LoadError::Library(dl_error()));
        }
        // SAFETY: each type is the declaration in the pinned c_api.h.
        unsafe {
            Ok(Api {
                create: symbol(library, c"ModelCalcerCreate")?,
                delete: symbol(library, c"ModelCalcerDelete")?,
                error: symbol(library, c"GetErrorString")?,
                load: symbol(library, c"LoadFullModelFromBuffer")?,
                float_count: symbol(library, c"GetFloatFeaturesCount")?,
                cat_count: symbol(library, c"GetCatFeaturesCount")?,
                dimensions: symbol(library, c"GetDimensionsCount")?,
                prediction_type: symbol(library, c"SetPredictionTypeString")?,
                calc: symbol(library, c"CalcModelPrediction")?,
                info_size: symbol(library, c"GetModelInfoValueSize")?,
                info: symbol(library, c"GetModelInfoValue")?,
            })
        }
    }

    /// The library's last error on this thread.
    fn last_error(&self) -> String {
        // SAFETY: only called right after a call reported failure, when the string is valid.
        let message = unsafe { (self.error)() };
        if message.is_null() {
            String::from("unknown CatBoost error")
        } else {
            unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// One head's model handle.
struct Calcer {
    handle: Handle,
    classes: usize,
}

/// Every head's model, owned by the worker thread.
pub(super) struct Models {
    api: Api,
    calcers: Vec<Calcer>,
    width: usize,
}

impl Drop for Models {
    fn drop(&mut self) {
        for calcer in &self.calcers {
            // SAFETY: created by ModelCalcerCreate on this thread and deleted once.
            unsafe { (self.api.delete)(calcer.handle) };
        }
    }
}

impl Models {
    /// Open the library and load each head from its checked bytes.
    pub(super) fn load(library: &Path, bundle: &VerifiedBundle) -> Result<Models, LoadError> {
        let api = Api::open(library)?;
        let mut models = Models {
            api,
            calcers: Vec::with_capacity(Head::ALL.len()),
            width: crate::contracts::PERMISSION_FEATURES.fields.len(),
        };
        let prediction_type = CString::new(CONTRACT.prediction_type.as_str())
            .map_err(|e| LoadError::Library(e.to_string()))?;
        for (policy, bytes) in bundle.policies.iter().zip(&bundle.models) {
            let head = policy.head;
            // SAFETY: no arguments; null is checked.
            let handle = unsafe { (models.api.create)() };
            if handle.is_null() {
                return Err(LoadError::Native(head, models.api.last_error()));
            }
            models.calcers.push(Calcer {
                handle,
                classes: policy.classes.len(),
            });
            // SAFETY: a live handle and a buffer that outlives the call.
            let loaded = unsafe { (models.api.load)(handle, bytes.as_ptr().cast(), bytes.len()) };
            if !loaded {
                return Err(LoadError::Native(head, models.api.last_error()));
            }
            if !unsafe { (models.api.prediction_type)(handle, prediction_type.as_ptr()) } {
                return Err(LoadError::Native(head, models.api.last_error()));
            }
            models.check(handle, policy)?;
        }
        Ok(models)
    }

    /// The model takes the contract's categorical features, scores the head's classes, and
    /// names them in the recorded order.
    fn check(&self, handle: Handle, policy: &HeadPolicy) -> Result<(), LoadError> {
        let head = policy.head;
        // SAFETY: a live, loaded handle.
        let (floats, cats, dimensions) = unsafe {
            (
                (self.api.float_count)(handle),
                (self.api.cat_count)(handle),
                (self.api.dimensions)(handle),
            )
        };
        if floats != 0 || cats != self.width {
            return Err(LoadError::FeatureDimension {
                expected: self.width,
                found: floats + cats,
            });
        }
        if dimensions != policy.classes.len() {
            return Err(LoadError::ModelDimension {
                head,
                expected: policy.classes.len(),
                found: dimensions,
            });
        }
        let names = self
            .class_names(handle)
            .map_err(|e| LoadError::Native(head, e))?;
        if names != policy.classes {
            check_classes(head, &names)?;
            return Err(LoadError::ClassOrder(head));
        }
        Ok(())
    }

    /// The class names the model records, in its scoring order.
    fn class_names(&self, handle: Handle) -> Result<Vec<String>, String> {
        let key = &CONTRACT.class_info.key;
        // SAFETY: a live handle; the key is passed with its length; the value is copied
        // before any other call.
        let text = unsafe {
            let size = (self.api.info_size)(handle, key.as_ptr().cast(), key.len());
            let value = (self.api.info)(handle, key.as_ptr().cast(), key.len());
            if value.is_null() || size == 0 {
                return Err(format!("the model records no {key}"));
            }
            std::slice::from_raw_parts(value.cast::<u8>(), size).to_vec()
        };
        let info: serde_json::Value =
            serde_json::from_slice(&text).map_err(|e| format!("{key}: {e}"))?;
        info.get(&CONTRACT.class_info.names)
            .and_then(|names| serde_json::from_value(names.clone()).ok())
            .ok_or_else(|| format!("{key} has no class names"))
    }
}

impl Scorer for Models {
    fn raw(&mut self, head: Head, batch: &[Vec<String>]) -> Result<Vec<f64>, String> {
        let calcer = &self.calcers[head.index()];
        if batch.iter().any(|vector| vector.len() != self.width) {
            return Err(format!("a vector is not {} features wide", self.width));
        }
        let values: Vec<Vec<CString>> = batch
            .iter()
            .map(|vector| {
                vector
                    .iter()
                    .map(|v| CString::new(v.as_str()))
                    .collect::<Result<_, _>>()
            })
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let rows: Vec<Vec<*const c_char>> = values
            .iter()
            .map(|row| row.iter().map(|v| v.as_ptr()).collect())
            .collect();
        let cats: Vec<*const *const c_char> = rows.iter().map(|row| row.as_ptr()).collect();
        // No float features: each document's float row is empty, never read.
        let floats: Vec<*const f32> = vec![NonNull::<f32>::dangling().as_ptr(); batch.len()];
        let mut out = vec![0.0_f64; batch.len() * calcer.classes];
        // SAFETY: a live handle; every pointer refers to a buffer alive for the call, sized as
        // the counts passed say.
        let ok = unsafe {
            (self.api.calc)(
                calcer.handle,
                batch.len(),
                floats.as_ptr(),
                0,
                cats.as_ptr(),
                self.width,
                out.as_mut_ptr(),
                out.len(),
            )
        };
        if ok {
            Ok(out)
        } else {
            Err(self.api.last_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::Value;

    use super::super::bundle::{self, model_path, sha256};
    use super::super::tests::{FX, real_bundle, settings};
    use super::super::*;

    /// The pinned library: `EVY_TEST_CATBOOST_LIBRARY`, else the git-ignored download under
    /// `training/permissions/artifacts/native/`.
    fn real_library() -> Option<PathBuf> {
        let path = std::env::var_os("EVY_TEST_CATBOOST_LIBRARY")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../training/permissions/artifacts/native")
                    .join(&CONTRACT.libraries[0].file)
            });
        if path.is_file() {
            Some(path)
        } else {
            eprintln!(
                "skipped: no CatBoost library at {} (set EVY_TEST_CATBOOST_LIBRARY or download \
                 it as training/permissions/README.md describes)",
                path.display()
            );
            None
        }
    }

    /// The real bundle and library copied into a fresh data directory, laid out as the
    /// fixture's settings say, after `edit` changes the bundle.
    fn host(edit: impl FnOnce(&Path)) -> Option<(tempfile::TempDir, ClassifierSettings)> {
        let (bundle, library) = (real_bundle()?, real_library()?);
        let settings = settings();
        let tmp = tempfile::tempdir().unwrap();
        let dir = settings.bundle_dir(tmp.path());
        std::fs::create_dir_all(&dir).unwrap();
        for entry in std::fs::read_dir(&bundle).unwrap() {
            let path = entry.unwrap().path();
            std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
        }
        let target = settings.library_path(tmp.path());
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(library, target).unwrap();
        edit(&dir);
        let settings = ClassifierSettings {
            max_file_bytes: crate::config::Settings::defaults()
                .classifier()
                .max_file_bytes,
            ..settings
        };
        Some((tmp, settings))
    }

    fn edit_manifest(dir: &Path, edit: impl FnOnce(&mut Value)) {
        let path = dir.join(&CONTRACT.manifest);
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut manifest);
        std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    }

    /// Swap two heads' model files and their recorded digests (so checksums still pass).
    fn swap_models(dir: &Path, a: Head, b: Head) {
        let (pa, pb) = (model_path(dir, a), model_path(dir, b));
        let (ba, bb) = (std::fs::read(&pa).unwrap(), std::fs::read(&pb).unwrap());
        std::fs::write(&pa, &bb).unwrap();
        std::fs::write(&pb, &ba).unwrap();
        edit_manifest(dir, |m| {
            m["heads"][a.index()]["model_sha256"] = Value::String(sha256(&bb));
            m["heads"][b.index()]["model_sha256"] = Value::String(sha256(&ba));
        });
    }

    fn load(edit: impl FnOnce(&Path)) -> Option<Result<Classifier, LoadError>> {
        let (tmp, settings) = host(edit)?;
        Some(Classifier::load(&settings, tmp.path()))
    }

    /// Every golden vector, through the whole prediction path, matches Python's probabilities
    /// within tolerance and resolves identically.
    #[tokio::test]
    async fn classifier_golden_vectors_match_python() {
        let Some((tmp, settings)) = host(|_| {}) else {
            return;
        };
        let classifier = Classifier::load(&settings, tmp.path()).unwrap();
        let verified =
            bundle::verify(&settings.bundle_dir(tmp.path()), settings.max_file_bytes).unwrap();
        let mut drift = [0.0_f64; 4];
        for golden in &verified.golden {
            let got = classifier
                .predict_vector(golden.vector.clone())
                .await
                .unwrap();
            let evidence = golden.vector[CONTRACT.evidence_index()] == CONTRACT.evidence.verified;
            for policy in &verified.policies {
                let head = policy.head;
                let ours = got.head(head);
                assert_eq!(ours.classes, policy.classes, "{head} class order");
                for (a, b) in ours.probabilities.iter().zip(golden.expected(head)) {
                    drift[head.index()] = drift[head.index()].max((a - b).abs());
                }
                let python = decide(policy, golden.expected(head).to_vec(), evidence);
                assert_eq!(
                    (&ours.label, ours.decision),
                    (&python.label, python.decision),
                    "{head} {}",
                    golden.id
                );
            }
        }
        for head in Head::ALL {
            println!(
                "{head}: max drift {:e} over {} golden vectors",
                drift[head.index()],
                verified.golden.len()
            );
            assert!(drift[head.index()] <= CONTRACT.parity_tolerance, "{head}");
            assert_eq!(drift[head.index()], classifier.parity().drift(head));
        }
    }

    /// Just below, at and just above each calibrated threshold, with the positive class not on
    /// top (so only the threshold can flag it) and on top (where it flags as the winner).
    #[test]
    fn classifier_real_thresholds_hold_at_the_boundary() {
        let Some(dir) = real_bundle() else {
            return;
        };
        let limit = crate::config::Settings::defaults()
            .classifier()
            .max_file_bytes;
        let verified = bundle::verify(&dir, limit).unwrap();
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

    #[test]
    fn classifier_refuses_swapped_model_files() {
        let Some(result) = load(|dir| swap_models(dir, Head::Access, Head::Action)) else {
            return;
        };
        assert!(matches!(result, Err(LoadError::SwappedHeads)), "{result:?}");
    }

    #[test]
    fn classifier_refuses_a_model_of_another_dimension() {
        let Some(result) = load(|dir| swap_models(dir, Head::Action, Head::Category)) else {
            return;
        };
        assert!(
            matches!(result, Err(LoadError::ModelDimension { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn classifier_refuses_a_bad_checksum() {
        let Some(result) = load(|dir| {
            let path = model_path(dir, Head::Risk);
            let mut bytes = std::fs::read(&path).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            std::fs::write(path, bytes).unwrap();
        }) else {
            return;
        };
        assert!(
            matches!(result, Err(LoadError::Checksum(Head::Risk))),
            "{result:?}"
        );
    }

    #[test]
    fn classifier_refuses_a_stale_contract() {
        let Some(result) = load(|dir| {
            edit_manifest(dir, |m| {
                m["contracts"]["features"]["version"] =
                    Value::from(crate::contracts::PERMISSION_FEATURES.version + 1);
            })
        }) else {
            return;
        };
        assert!(
            matches!(result, Err(LoadError::StaleContract(Contract::Features))),
            "{result:?}"
        );
    }

    #[test]
    fn classifier_refuses_a_feature_dimension_mismatch() {
        let Some(result) = load(|dir| {
            edit_manifest(dir, |m| {
                m["features"].as_array_mut().unwrap().pop();
            })
        }) else {
            return;
        };
        assert!(
            matches!(result, Err(LoadError::FeatureDimension { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn classifier_encoder_rejects_unknown_enum_values() {
        let Some((tmp, settings)) = host(|_| {}) else {
            return;
        };
        let classifier = Classifier::load(&settings, tmp.path()).unwrap();
        let fields = &crate::contracts::PERMISSION_FEATURES.fields;
        let mut facts = serde_json::Map::new();
        facts.insert(
            fields[0].name.clone(),
            Value::String(format!("{}{}", fields[0].values[0], fields[0].values[0])),
        );
        assert!(matches!(
            classifier.predict(&facts).await,
            Err(PredictError::Invalid(_))
        ));
        let known = FX.predictions[0].vector.clone();
        assert!(classifier.predict_vector(known).await.is_ok());
    }

    #[test]
    fn classifier_reports_a_missing_or_unpinned_library() {
        let Some((tmp, settings)) = host(|_| {}) else {
            return;
        };
        let library = settings.library_path(tmp.path());
        std::fs::write(&library, b"not the pinned library").unwrap();
        let result = Classifier::load(&settings, tmp.path());
        assert!(matches!(result, Err(LoadError::Library(_))), "{result:?}");
        std::fs::remove_file(&library).unwrap();
        let startup = Startup::start(&settings, tmp.path());
        assert!(
            matches!(startup, Startup::Unavailable(LoadError::Library(_))),
            "{startup:?}"
        );
        assert!(startup.classifier().is_none());
    }

    /// Startup reads only the data directory: a copied bundle and library, no network and no
    /// training checkout.
    #[tokio::test]
    async fn classifier_starts_offline_from_the_data_directory() {
        let Some((tmp, settings)) = host(|_| {}) else {
            return;
        };
        let startup = tokio::task::spawn_blocking({
            let dir = tmp.path().to_owned();
            move || Startup::start(&settings, &dir)
        })
        .await
        .unwrap();
        let classifier = startup
            .classifier()
            .unwrap_or_else(|| panic!("{}", startup.log_line()));
        let vector = FX.predictions[0].vector.clone();
        let got = classifier.predict_vector(vector).await.unwrap();
        for head in Head::ALL {
            let sum: f64 = got.head(head).probabilities.iter().sum();
            assert!((sum - 1.0).abs() <= CONTRACT.probability_sum_tolerance);
        }
    }
}
