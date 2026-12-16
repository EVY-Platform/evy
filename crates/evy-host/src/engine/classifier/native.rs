//! The `CatBoost` 1.2.8 model library (`catboost/libs/model_interface/c_api.h`), bound by hand and
//! loaded at runtime from a configured path, so the binary links and starts without it.
//!
//! The file's digest must be one the classifier contract pins before it is opened. Only the
//! handful of calls the classifier needs are resolved. Every handle is created, used and deleted
//! on the classifier worker: [`Models`] holds raw pointers, so it is neither `Send` nor `Sync`
//! and the compiler keeps it on that thread. The library stays loaded for the life of the
//! process (the function pointers must never outlive it).

#![expect(
    unsafe_code,
    reason = "hand-written FFI binding to the CatBoost C API through dlopen"
)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Read as _;
use std::path::Path;
use std::ptr::NonNull;

use data_encoding::HEXLOWER;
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
    Ok(HEXLOWER.encode(&hasher.finalize()))
}

fn dl_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated string valid until the next dl call.
    let message = unsafe { libc::dlerror() };
    if message.is_null() {
        String::from("unknown dynamic loader error")
    } else {
        // SAFETY: not null, so a NUL-terminated string valid until the next dl call.
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Resolve `name` as a function pointer of type `T`.
///
/// # Safety
/// `library` must be a live handle from `dlopen`, not yet passed to `dlclose`, and `T` must be
/// the `extern "C"` function type the library exports under `name`.
unsafe fn symbol<T: Copy>(library: *mut c_void, name: &CStr) -> Result<T, LoadError> {
    debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    // SAFETY: `library` is a live dlopen handle and `name` is NUL-terminated.
    let pointer = unsafe { libc::dlsym(library, name.as_ptr()) };
    if pointer.is_null() {
        return Err(LoadError::Library(format!(
            "no {} ({})",
            name.to_string_lossy(),
            dl_error()
        )));
    }
    // SAFETY: the caller guarantees `T` is the exported function's pointer type, which has the
    // size of a data pointer (checked above in debug builds).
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
            .map_err(|_nul| LoadError::Library(format!("{} has a NUL byte", path.display())))?;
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
            // SAFETY: not null, so a NUL-terminated string owned by the library.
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
            // SAFETY: a live handle and a NUL-terminated string that outlives the call.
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
        let cats: Vec<*const *const c_char> = rows.iter().map(Vec::as_ptr).collect();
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
    use serde_json::Value;

    use super::super::bundle::tests::{edit_manifest, synthetic};
    use super::super::bundle::{self, Files, model_file, sha256};
    use super::super::tests::{FX, read_bundle, real_bundle, real_library, settings};
    use super::super::*;

    /// Swap two heads' model files and their recorded digests (so checksums still pass).
    fn swap_models(files: &mut Files<Vec<u8>>, a: Head, b: Head) {
        let (fa, fb) = (model_file(a), model_file(b));
        let (ba, bb) = (files[&fa].clone(), files[&fb].clone());
        *files = edit_manifest(files, |m| {
            m["heads"][a.index()]["model_sha256"] = Value::String(sha256(&bb));
            m["heads"][b.index()]["model_sha256"] = Value::String(sha256(&ba));
        });
        files.insert(fa, bb);
        files.insert(fb, ba);
    }

    /// The bundle under test, after `edit` changes its files, on the real library.
    fn load(edit: impl FnOnce(&mut Files<Vec<u8>>)) -> Result<Classifier, LoadError> {
        let mut files = read_bundle(&real_bundle());
        edit(&mut files);
        Classifier::load(&settings(), bundle::verify(&files)?, &real_library())
    }

    /// Scores every golden vector and prints per-head probability drift from the exported
    /// scores. The same Rust decision function runs on both score sets, so agreement means the
    /// decision stayed stable and a mistake shared by both calls stays hidden.
    #[tokio::test]
    async fn classifier_golden_vectors_match_python() {
        let classifier = load(|_| {}).unwrap();
        let verified = bundle::verify(&read_bundle(&real_bundle())).unwrap();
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
                for (a, b) in ours.probabilities.iter().zip(golden.expected(head)) {
                    drift[head.index()] = drift[head.index()].max((a - b).abs());
                }
                let from_exported_scores = decide(policy, golden.expected(head).to_vec(), evidence);
                assert_eq!(
                    (&ours.label, ours.decision),
                    (&from_exported_scores.label, from_exported_scores.decision),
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

    #[test]
    fn classifier_refuses_swapped_model_files() {
        let result = load(|files| swap_models(files, Head::Access, Head::Action));
        assert!(matches!(result, Err(LoadError::SwappedHeads)), "{result:?}");
    }

    #[test]
    fn classifier_refuses_a_model_of_another_dimension() {
        let result = load(|files| swap_models(files, Head::Action, Head::Category));
        assert!(
            matches!(result, Err(LoadError::ModelDimension { .. })),
            "{result:?}"
        );
    }

    /// Refuses a stand-in library and a missing one. The synthetic bundle needs no artifact.
    #[test]
    fn classifier_reports_a_missing_or_unpinned_library() {
        let settings = settings();
        let tmp = tempfile::tempdir().unwrap();
        let bundle = || bundle::verify(&synthetic(|_| {})).unwrap();
        let library =
            (settings.library_dir(tmp.path())).join(&CONTRACT.this_library().unwrap().file);
        std::fs::create_dir_all(library.parent().unwrap()).unwrap();
        std::fs::write(&library, b"not the pinned library").unwrap();
        let result = Classifier::load(&settings, bundle(), &library);
        assert!(matches!(result, Err(LoadError::Library(_))), "{result:?}");
        std::fs::remove_file(&library).unwrap();
        let result = Classifier::load(&settings, bundle(), &library);
        assert!(matches!(result, Err(LoadError::Library(_))), "{result:?}");
    }

    /// Startup reads only the library folder: the packaged bundle is compiled in. No network and
    /// no training checkout.
    #[tokio::test]
    async fn classifier_starts_offline_from_the_data_directory() {
        let settings = crate::config::Settings::defaults().classifier().clone();
        let libraries = real_library().parent().unwrap().to_owned();
        let classifier = tokio::task::spawn_blocking(move || start(&settings, &libraries))
            .await
            .unwrap()
            .unwrap_or_else(|e| panic!("{e}"));
        let vector = FX.predictions[0].vector.clone();
        let got = classifier.predict_vector(vector).await.unwrap();
        for head in Head::ALL {
            let sum: f64 = got.head(head).probabilities.iter().sum();
            assert!((sum - 1.0).abs() <= CONTRACT.probability_sum_tolerance);
        }
    }
}
