//! Changes to files and folders whose failure has one meaning for every caller: writing a file all
//! or nothing, copying a tree, making a change durable, removing what may be gone, and holding a lock file.

use std::fs::{File, FileTimes, TryLockError};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use evy_contracts::FILES;

/// Makes the names in `folder` durable: a file created in it or renamed into it is still there after
/// a power loss. A file system that cannot sync a folder keeps its names its own way.
pub(crate) fn sync_dir(folder: &Path) -> std::io::Result<()> {
    unless_unsupported(File::open(folder)?.sync_all())
}

fn unless_unsupported(synced: std::io::Result<()>) -> std::io::Result<()> {
    match synced {
        // ENOTSUP, or EINVAL as `fsync(2)` says it.
        Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) => Ok(()),
        synced => synced,
    }
}

/// Makes what is at `paths` now durable, whether something is there or nothing.
pub(crate) fn sync_paths(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        let syncing = || format!("syncing {}", path.display());
        let folder = path.parent().with_context(syncing)?;
        let folder = File::open(folder).with_context(syncing)?;
        sync_in(&folder, path).with_context(syncing)?;
    }
    Ok(())
}

/// Syncs what is at `path` and its name in `folder`: one call for all of their file system.
#[cfg(target_os = "linux")]
fn sync_in(folder: &File, _path: &Path) -> std::io::Result<()> {
    Ok(rustix::fs::syncfs(folder)?)
}

/// Syncs what is at `path` and its name in `folder`. Each file goes to the drive on its own, and the
/// drive then writes all it holds once.
#[cfg(not(target_os = "linux"))]
fn sync_in(folder: &File, path: &Path) -> std::io::Result<()> {
    send_to_drive(path)?;
    unless_unsupported(folder.sync_all())
}

#[cfg(not(target_os = "linux"))]
fn send_to_drive(path: &Path) -> std::io::Result<()> {
    let kind = match path.symlink_metadata() {
        Ok(meta) => meta.file_type(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    // The folder a link is in holds all of it.
    if kind.is_symlink() {
        return Ok(());
    }
    if kind.is_dir() {
        for entry in std::fs::read_dir(path)? {
            send_to_drive(&entry?.path())?;
        }
    }
    unless_unsupported(rustix::fs::fsync(File::open(path)?).map_err(Into::into))
}

/// Runs `work`, which changes many files or syncs one, off the async threads. `what` names it if its
/// thread fails. An abandoned `work` runs on until it ends.
pub(crate) async fn blocking<T: Send + 'static>(
    what: &'static str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work).await.context(what)?
}

/// Removes the file `path`, unless there is no such file.
pub(crate) fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Removes a file or a folder tree; a missing one is fine. Read-only folders inside are made
/// writable first (npm and uv leave some).
pub(crate) fn remove_path(path: &Path) -> Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if !meta.is_dir() {
        return std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()));
    }
    if std::fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    make_writable(path);
    std::fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))
}

/// Copies the file, link or folder tree `from` to `to`, where nothing is: contents, modes, links and
/// the times of files. A socket is left out, since it belongs to a process.
pub(crate) fn copy_path(from: &Path, to: &Path) -> Result<()> {
    let copying = || format!("copying {} to {}", from.display(), to.display());
    let meta = from.symlink_metadata().with_context(copying)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = std::fs::read_link(from).with_context(copying)?;
        return std::os::unix::fs::symlink(target, to).with_context(copying);
    }
    if kind.is_dir() {
        std::fs::create_dir(to).with_context(copying)?;
        for entry in std::fs::read_dir(from).with_context(copying)? {
            let entry = entry.with_context(copying)?;
            if !entry.file_type().with_context(copying)?.is_socket() {
                copy_path(&entry.path(), &to.join(entry.file_name()))?;
            }
        }
        // Last, since nothing can be created in a read-only folder.
        return std::fs::set_permissions(to, meta.permissions()).with_context(copying);
    }
    ensure!(
        kind.is_file(),
        "{} is no file, link or folder",
        from.display()
    );
    std::fs::copy(from, to).with_context(copying)?;
    let times = FileTimes::new().set_modified(meta.modified().with_context(copying)?);
    (File::open(to).and_then(|file| file.set_times(times))).with_context(copying)
}

#[cfg(unix)]
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Ok(meta) = dir.symlink_metadata()
        && meta.is_dir()
    {
        let mode = meta.permissions().mode() | FILES.private_dir_mode;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the removal that follows reports a folder that stayed read-only"
        )]
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

/// Holds the lock file `path` until dropped; waits for another holder.
pub(crate) async fn lock(path: &Path) -> Result<File> {
    let path = path.to_path_buf();
    blocking("waiting for a lock", move || {
        let file = lock_file(&path)?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(file)
    })
    .await
}

/// Holds the lock file `path` until dropped, unless there is another holder.
pub(crate) fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// Whether the lock file `path` has a holder. Creates nothing.
pub(crate) fn is_locked(path: &Path) -> Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("looking at the lock {}", path.display()))
        }
    }
}

fn lock_file(path: &Path) -> Result<File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

pub(crate) fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not valid UTF-8", path.display()))
}

/// Write `bytes` to `path` atomically: write `<path>.tmp` (for Pi not `*.jsonl`, so pi-acp never
/// scans it), fsync, rename. Creates the parent directory. Used for the adapters' config and
/// import files.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with(path, bytes, |name| File::create(name))
}

/// Write a generated profile containing an ephemeral credential with owner-only permissions.
#[cfg(unix)]
pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_mode(path, bytes, FILES.private_mode)
}

/// Write a generated program only the owner may read, change or run.
#[cfg(unix)]
pub(crate) fn write_atomic_executable(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_mode(path, bytes, FILES.private_executable_mode)
}

/// [`write_atomic`] with the file created under `mode`, so it is never readable by others.
#[cfg(unix)]
fn write_atomic_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    write_atomic_with(path, bytes, |name| {
        match std::fs::remove_file(name) {
            Ok(()) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(name)
    })
}

fn write_atomic_with(
    path: &Path,
    bytes: &[u8],
    open: impl FnOnce(&Path) -> std::io::Result<File>,
) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let tmp = temporary(path);
    let written = (|| -> std::io::Result<()> {
        let mut f = open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the write already failed, and that error is the one to report"
        )]
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    sync_dir(parent).with_context(|| format!("syncing {}", parent.display()))
}

/// Where [`write_atomic`] writes `path` first.
fn temporary(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Makes every [`write_atomic`] of `path` fail, and nothing else: reading or removing it works.
#[cfg(test)]
pub(crate) fn block_atomic_write(path: &Path) {
    std::fs::create_dir_all(temporary(path)).unwrap();
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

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
    fn a_read_only_folder_is_removed_with_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        let inner = folder.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("file"), "").unwrap();
        std::fs::set_permissions(&inner, PermissionsExt::from_mode(0o500)).unwrap();
        remove_path(&folder).unwrap();
        assert!(!folder.exists());
        remove_path(&folder).unwrap();
    }

    #[test]
    fn a_copied_folder_is_like_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::create_dir_all(from.join("closed")).unwrap();
        std::fs::write(from.join("closed/program"), "text").unwrap();
        std::os::unix::fs::symlink("nowhere", from.join("link")).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH;
        let file = File::open(from.join("closed/program")).unwrap();
        file.set_times(FileTimes::new().set_modified(old)).unwrap();
        for (name, mode) in [("closed/program", 0o500), ("closed", 0o500)] {
            std::fs::set_permissions(from.join(name), PermissionsExt::from_mode(mode)).unwrap();
        }
        let _socket = std::os::unix::net::UnixListener::bind(from.join("socket")).unwrap();
        copy_path(&from, &to).unwrap();

        let program = to.join("closed/program");
        assert_eq!(std::fs::read(&program).unwrap(), b"text");
        assert_eq!(program.metadata().unwrap().modified().unwrap(), old);
        for name in ["closed/program", "closed"] {
            let mode = to.join(name).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o500, "{name}");
        }
        let link = std::fs::read_link(to.join("link")).unwrap();
        assert_eq!(link, Path::new("nowhere"));
        assert!(!to.join("socket").exists());
        copy_path(&from, &to).unwrap_err();
        for folder in [from, to] {
            remove_path(&folder).unwrap();
        }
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

    #[test]
    fn what_is_at_a_path_is_synced_and_so_is_that_nothing_is() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("inner")).unwrap();
        std::fs::write(folder.join("inner/file"), "text").unwrap();
        std::os::unix::fs::symlink("nowhere", folder.join("link")).unwrap();
        sync_paths(&[folder.clone(), folder.join("link"), folder.join("missing")]).unwrap();
        let nowhere = sync_paths(&[folder.join("missing/file")]).unwrap_err();
        assert!(nowhere.to_string().starts_with("syncing "), "{nowhere:#}");
    }

    #[test]
    fn a_folder_that_cannot_be_synced_fails_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let mode =
            |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
        // Files can be created in it, but it cannot be opened.
        mode(0o300);
        let written = write_atomic(&folder.join("file"), b"text");
        mode(0o700);
        let error = format!("{:#}", written.unwrap_err());
        assert!(error.contains("syncing"), "{error}");
    }
}
