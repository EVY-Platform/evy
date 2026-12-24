//! Changes to files and folders whose failure has one meaning for every caller: making a folder's
//! names durable, and removing a file that may be gone.

use std::fs::File;
use std::io::{ErrorKind, Result};
use std::path::Path;

use anyhow::Context as _;

/// Makes the names in `folder` durable: a file created in it or renamed into it is still there after
/// a power loss. A file system that cannot sync a folder keeps its names its own way.
pub(crate) fn sync_dir(folder: &Path) -> Result<()> {
    unless_unsupported(File::open(folder)?.sync_all())
}

fn unless_unsupported(synced: Result<()>) -> Result<()> {
    match synced {
        // ENOTSUP, or EINVAL as `fsync(2)` says it.
        Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) => Ok(()),
        synced => synced,
    }
}

/// Removes the file `path`, unless there is no such file.
pub(crate) fn remove_if_present(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_file_counts_as_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("record");
        std::fs::write(&file, "").unwrap();
        remove_if_present(&file).unwrap();
        assert!(!file.exists());
        remove_if_present(&file).unwrap();
        let folder = remove_if_present(dir.path()).unwrap_err();
        assert!(folder.to_string().starts_with("removing "), "{folder:#}");
    }

    #[test]
    fn only_a_folder_that_cannot_be_synced_is_let_pass() {
        let dir = tempfile::tempdir().unwrap();
        sync_dir(dir.path()).unwrap();
        let missing = sync_dir(&dir.path().join("missing")).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
        for kind in [ErrorKind::Unsupported, ErrorKind::InvalidInput] {
            unless_unsupported(Err(kind.into())).unwrap();
        }
        let full = unless_unsupported(Err(ErrorKind::StorageFull.into())).unwrap_err();
        assert_eq!(full.kind(), ErrorKind::StorageFull);
    }
}
