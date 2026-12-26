//! The `CatBoost` 1.2.8 model library (`catboost/libs/model_interface/c_api.h`), bound by hand and
//! loaded at runtime from a configured path. The binary links without it, so a missing library shows
//! only when the classifier starts.
//!
//! The file's digest must be the one `config/install/catboost.json` pins before it is opened. Only the
//! handful of calls the classifier needs are resolved. Every handle is created, used and deleted
//! on one thread of the classifier's program: [`Models`] holds raw pointers, so it is neither `Send` nor `Sync`
//! and the compiler keeps it on that thread. The library stays loaded for the life of the
//! process (the function pointers must never outlive it).

#![expect(
    unsafe_code,
    reason = "hand-written FFI binding to the CatBoost C API through dlopen"
)]

use crate::digest::sha256_hex_read;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::ptr::NonNull;

use super::bundle::{CONTRACT, HeadPolicy, VerifiedBundle, check_classes};
use super::heads::{Head, LoadError, Scorer};
use crate::deps::system::Build;
use crate::deps::{self, Registry};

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

/// The library pinned for this computer, and the version it is of.
pub(super) fn this_library() -> Result<(&'static Build, &'static str), LoadError> {
    let pinned = deps::registry().and_then(Registry::step_checker);
    pinned.map_err(|e| LoadError::Library(format!("{e:#}")))
}

fn file_sha256(path: &Path) -> Result<String, LoadError> {
    let file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            LoadError::Library(format!("{} is missing", path.display()))
        }
        _ => LoadError::Library(format!("cannot read {}: {e}", path.display())),
    })?;
    let (digest, _) = sha256_hex_read(file)
        .map_err(|e| LoadError::Library(format!("cannot read {}: {e}", path.display())))?;
    Ok(digest)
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
    /// Check the file against the pinned digest, then open it and resolve every entry point.
    fn open(path: &Path) -> Result<Api, LoadError> {
        let digest = file_sha256(path)?;
        let (pinned, version) = this_library()?;
        if digest != pinned.sha256 {
            return Err(LoadError::Library(format!(
                "{} is not the pinned CatBoost {version} build (sha256 {digest})",
                path.display(),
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

struct Calcer {
    handle: Handle,
    classes: usize,
}

/// Every head's model, owned by the thread that loaded them.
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
    pub(super) fn load(library: &Path, bundle: &VerifiedBundle) -> Result<Models, LoadError> {
        let api = Api::open(library)?;
        let mut models = Models {
            api,
            calcers: Vec::with_capacity(Head::ALL.len()),
            width: crate::engine::classifier::features::PERMISSION_FEATURES
                .fields
                .len(),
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

    use super::{Models, this_library};
    use crate::digest::sha256_hex;
    use crate::engine::classifier::bundle::tests::{edit_manifest, synthetic};
    use crate::engine::classifier::bundle::{self, Files, model_file};
    use crate::engine::classifier::tests::{read_bundle, real_bundle, real_library};
    use crate::engine::classifier::*;

    /// Swap two heads' model files and their recorded digests (so checksums still pass).
    fn swap_models(files: &mut Files<Vec<u8>>, a: Head, b: Head) {
        let (fa, fb) = (model_file(a), model_file(b));
        let (ba, bb) = (files[&fa].clone(), files[&fb].clone());
        *files = edit_manifest(files, |m| {
            m["heads"][a.index()]["model_sha256"] = Value::String(sha256_hex(&bb));
            m["heads"][b.index()]["model_sha256"] = Value::String(sha256_hex(&ba));
        });
        files.insert(fa, bb);
        files.insert(fb, ba);
    }

    /// The bundle under test, after `edit` changes its files, on the real library.
    fn load(edit: impl FnOnce(&mut Files<Vec<u8>>)) -> Result<Loaded<Models>, LoadError> {
        let mut files = read_bundle(&real_bundle());
        edit(&mut files);
        Loaded::native(bundle::verify(&files)?, &real_library())
    }

    /// Loading already checked every golden vector's scores and decisions against the export
    /// (`parity`): this prints how close they came.
    #[test]
    fn classifier_golden_vectors_match_python() {
        let classifier = load(|_| {}).unwrap();
        println!("{}", classifier.parity.describe());
        let verified = bundle::verify(&read_bundle(&real_bundle())).unwrap();
        assert!(!verified.golden.is_empty());
        assert_eq!(classifier.parity.vectors, verified.golden.len());
    }

    #[test]
    fn classifier_refuses_swapped_model_files() {
        let result = load(|files| swap_models(files, Head::Access, Head::Action)).err();
        assert!(
            matches!(result, Some(LoadError::SwappedHeads)),
            "{result:?}"
        );
    }

    #[test]
    fn classifier_refuses_a_model_of_another_dimension() {
        let result = load(|files| swap_models(files, Head::Action, Head::Category)).err();
        assert!(
            matches!(result, Some(LoadError::ModelDimension { .. })),
            "{result:?}"
        );
    }

    /// The synthetic bundle needs no artifact.
    #[test]
    fn classifier_reports_a_missing_or_unpinned_library() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle = || bundle::verify(&synthetic(|_| {})).unwrap();
        let library = tmp.path().join(&this_library().unwrap().0.file);
        std::fs::write(&library, b"not the pinned library").unwrap();
        let result = Loaded::native(bundle(), &library).err();
        assert!(matches!(result, Some(LoadError::Library(_))), "{result:?}");
        std::fs::remove_file(&library).unwrap();
        let result = Loaded::native(bundle(), &library).err();
        assert!(matches!(result, Some(LoadError::Library(_))), "{result:?}");
    }
}
