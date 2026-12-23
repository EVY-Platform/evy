//! The data folder: where each file goes, the single-process lock and the secret key.
//!
//! ```text
//! host.lock                     single-process lock
//! secret.key                    Iroh secret key, 32 raw bytes hex-encoded, mode 0600
//! evy.db                        SQLite
//! sync.addr                     bound sync socket addresses (written by the engine)
//! logs/host.log                 engine log
//! logs/ollama.log               output of an `ollama serve` this host spawned
//! logs/hermes-gateway.log       output of the Hermes gateway
//! runtimes/installs/<runtime>-<identity>/   a pinned runtime install (see `runtime::install`)
//! runtimes/pi/home/             Pi's HOME; its profile and sessions are in agent/ below it
//! runtimes/pi/workspace/        Pi's working folder and session cwd
//! runtimes/pi/process.json      the running pi-acp process, for cleanup after a crash
//! runtimes/<runtime>/commands.mark   marks the processes a launch's commands start, to end them
//! runtimes/hermes/data/         HERMES_HOME (profile at profiles/evy/)
//! runtimes/hermes/workspace/    Hermes' working folder and session cwd
//! runtimes/hermes/gateway-locks/   the gateway's lock folder
//! runtimes/hermes/gateway.json  the running gateway, for cleanup after a crash
//! permissions/                  owner-only (0700), never inside a runtime folder
//! permissions/permissions.sqlite3   grants, operation records and audit history
//! hooks/evy-hook.ts             EVY's Pi hook, written at every launch and named in Pi's settings
//! classifier/                   the pinned `CatBoost` library
//! ```
//!
//! Most of these names are in `LAYOUT` below. The runtimes' own files are named in
//! `config/runtimes/`, and the classifier's folder in `config/host.json`.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use data_encoding::{HEXLOWER, HEXLOWER_PERMISSIVE};
use iroh::SecretKey;

use crate::runtime_names::RuntimeKind;

struct LayoutNames {
    lock: &'static str,
    secret_key: &'static str,
    db: &'static str,
    sync_addr: &'static str,
    logs: &'static str,
    host_log: &'static str,
    ollama_log: &'static str,
    runtimes: &'static str,
    /// Below `runtimes`: the runtime installs, one folder per runtime and identity.
    installs: &'static str,
    pi_home: &'static str,
    hermes_data: &'static str,
    workspace: &'static str,
    permissions: &'static str,
    permissions_db: &'static str,
    hooks: &'static str,
}

static LAYOUT: LayoutNames = LayoutNames {
    lock: "host.lock",
    secret_key: "secret.key",
    db: "evy.db",
    sync_addr: "sync.addr",
    logs: "logs",
    host_log: "host.log",
    ollama_log: "ollama.log",
    runtimes: "runtimes",
    installs: "installs",
    pi_home: "home",
    hermes_data: "data",
    workspace: "workspace",
    permissions: "permissions",
    permissions_db: "permissions.sqlite3",
    hooks: "hooks",
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLayout {
    pub(super) root: PathBuf,
    pub(super) installs: Option<PathBuf>,
}

impl DataLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DataLayout {
            root: root.into(),
            installs: None,
        }
    }

    pub fn installs_dir(&self) -> PathBuf {
        self.installs
            .clone()
            .unwrap_or_else(|| self.root.join(LAYOUT.runtimes).join(LAYOUT.installs))
    }

    pub(crate) fn lock_file(&self) -> PathBuf {
        self.root.join(LAYOUT.lock)
    }

    pub(crate) fn secret_key(&self) -> PathBuf {
        self.root.join(LAYOUT.secret_key)
    }

    pub fn db(&self) -> PathBuf {
        self.root.join(LAYOUT.db)
    }

    pub fn sync_addr(&self) -> PathBuf {
        self.root.join(LAYOUT.sync_addr)
    }

    pub(crate) fn logs_dir(&self) -> PathBuf {
        self.root.join(LAYOUT.logs)
    }

    pub fn host_log(&self) -> PathBuf {
        self.logs_dir().join(LAYOUT.host_log)
    }

    pub(crate) fn ollama_log(&self) -> PathBuf {
        self.logs_dir().join(LAYOUT.ollama_log)
    }

    pub(crate) fn runtime_dir(&self, kind: RuntimeKind) -> PathBuf {
        self.root.join(LAYOUT.runtimes).join(kind.as_str())
    }

    /// Pi's `HOME`; its config lives in `agent/` below it.
    pub fn pi_home(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi).join(LAYOUT.pi_home)
    }

    pub fn pi_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi).join(LAYOUT.workspace)
    }

    /// Hermes' `HERMES_HOME`; the `evy` profile lives in `profiles/evy/`.
    pub fn hermes_data(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes)
            .join(LAYOUT.hermes_data)
    }

    pub fn hermes_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes).join(LAYOUT.workspace)
    }

    /// The folders the runtimes write. Nothing private to the host may live in or above one of
    /// them.
    pub(crate) fn runtime_folders(&self) -> [PathBuf; 4] {
        [
            self.pi_home(),
            self.pi_workspace(),
            self.hermes_data(),
            self.hermes_workspace(),
        ]
    }

    /// `permissions/`: the permission store with SQLite's side files. Only the owner may enter
    /// it, and it is outside every runtime folder, chat storage and sync.
    pub(crate) fn permissions_dir(&self) -> PathBuf {
        self.root.join(LAYOUT.permissions)
    }

    pub fn permissions_db(&self) -> PathBuf {
        self.permissions_dir().join(LAYOUT.permissions_db)
    }

    /// `hooks/`: EVY's Pi hook, written at every launch.
    pub fn hooks_dir(&self) -> PathBuf {
        self.root.join(LAYOUT.hooks)
    }

    pub(crate) fn create_dirs(&self) -> Result<()> {
        let mounts = self.runtime_folders();
        for dir in [self.root.clone(), self.logs_dir()].iter().chain(&mounts) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        create_private_dir(&self.permissions_dir())
    }

    pub fn lock(&self) -> Result<HostLock> {
        HostLock::acquire(&self.lock_file())
    }

    pub fn load_or_create_secret_key(&self) -> Result<SecretKey> {
        load_or_create_secret_key(&self.secret_key())
    }
}

pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, crate::contracts::FILES.private_dir_mode);
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(crate::contracts::FILES.private_dir_mode);
        std::fs::set_permissions(dir, mode)
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

/// One process per data dir: an OS advisory lock on `host.lock` (`File::try_lock`), released when
/// this value is dropped or the process dies.
#[derive(Debug)]
pub struct HostLock {
    file: File,
    path: PathBuf,
}

impl HostLock {
    /// Fails if another holder (any process, or another `HostLock` in this one) has it.
    fn acquire(path: &Path) -> Result<HostLock> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(HostLock {
                file,
                path: path.to_path_buf(),
            }),
            Err(std::fs::TryLockError::WouldBlock) => bail!(
                "this data dir is in use by another EVY host ({})",
                path.display()
            ),
            Err(std::fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for HostLock {
    fn drop(&mut self) {
        // Closing the file is not enough: a child being spawned holds a copy of it until it execs.
        // If this fails, closing still releases the lock once that child has started.
        let _ = self.file.unlock();
    }
}

/// Load a secret key stored as 64 hex chars (32 raw bytes), or create one with mode 0600.
///
/// A new key is written and synced to a temporary file in the same directory, then published
/// with `hard_link`, which never replaces an existing file: `secret.key` only ever appears
/// complete, and when two processes create it at once, both use the one that was linked first.
pub fn load_or_create_secret_key(path: &Path) -> Result<SecretKey> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_secret_key(path, &text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => create_secret_key(path),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn parse_secret_key(path: &Path, text: &str) -> Result<SecretKey> {
    let bytes = HEXLOWER_PERMISSIVE
        .decode(text.trim().as_bytes())
        .with_context(|| format!("{} is not hex", path.display()))?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_wrong_length| anyhow!("{} must hold 32 bytes", path.display()))?;
    Ok(SecretKey::from_bytes(&bytes))
}

fn create_secret_key(path: &Path) -> Result<SecretKey> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let key = SecretKey::generate();
    let tmp = parent.join(format!(".secret.key.{}.tmp", uuid::Uuid::new_v4().simple()));
    let published = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, crate::contracts::FILES.private_mode);
        let mut f = opts.open(&tmp)?;
        f.write_all(HEXLOWER.encode(&key.to_bytes()).as_bytes())?;
        f.sync_all()?;
        std::fs::hard_link(&tmp, path)
    })();
    let _ = std::fs::remove_file(&tmp);
    match published {
        Ok(()) => {
            // Make the new name durable too (best effort).
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(key)
        }
        // Another process created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            parse_secret_key(path, &text)
        }
        Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
    }
}

/// The host ID: the key's Iroh public key (`EndpointId`) as 64 lowercase hex chars.
pub fn host_id(key: &SecretKey) -> String {
    key.public().to_string()
}

pub fn short_id(host_id: &str) -> &str {
    host_id.get(..8).unwrap_or(host_id)
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::config::HostConfig;
    use crate::runtime_names::BrowserTarget;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        layout: LayoutCase,
        secret_key: SecretKeyCase,
        /// Read by the `config` tests.
        #[serde(rename = "peer_addrs")]
        _peer_addrs: serde::de::IgnoredAny,
        /// Read by the `config::operational` tests.
        #[serde(rename = "operational")]
        _operational: serde::de::IgnoredAny,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LayoutCase {
        data_dir: PathBuf,
        host_name: String,
        paths: LayoutPaths,
        created_root: String,
        /// Octal permission bits of the permission directory, and looser ones that
        /// `create_dirs` resets.
        private_dir_mode: String,
        loose_dir_mode: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LayoutPaths {
        lock_file: PathBuf,
        secret_key: PathBuf,
        db: PathBuf,
        sync_addr: PathBuf,
        host_log: PathBuf,
        ollama_log: PathBuf,
        pi_home: PathBuf,
        pi_workspace: PathBuf,
        hermes_data: PathBuf,
        hermes_workspace: PathBuf,
        permissions_dir: PathBuf,
        permissions_db: PathBuf,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SecretKeyCase {
        created_root: String,
        file: String,
        hex_chars: usize,
        /// Octal permission bits.
        mode: String,
        short_id_chars: usize,
        interrupted: LeftoverFile,
        stale: LeftoverFile,
        /// Racing first launches: rounds, and launchers per round.
        rounds: usize,
        launchers: usize,
        invalid: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LeftoverFile {
        file: String,
        content: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/config.json")).unwrap()
    });

    #[test]
    fn layout_paths() {
        let case = &FX.layout;
        let want = &case.paths;
        let l = DataLayout::new(&case.data_dir);
        assert_eq!(l.lock_file(), want.lock_file);
        assert_eq!(l.secret_key(), want.secret_key);
        assert_eq!(l.db(), want.db);
        assert_eq!(l.sync_addr(), want.sync_addr);
        assert_eq!(l.host_log(), want.host_log);
        assert_eq!(l.ollama_log(), want.ollama_log);
        assert_eq!(l.pi_home(), want.pi_home);
        assert_eq!(l.pi_workspace(), want.pi_workspace);
        assert_eq!(l.hermes_data(), want.hermes_data);
        assert_eq!(l.hermes_workspace(), want.hermes_workspace);
        assert_eq!(l.permissions_dir(), want.permissions_dir);
        assert_eq!(l.permissions_db(), want.permissions_db);
        assert_eq!(
            HostConfig::new(
                case.host_name.as_str(),
                &case.data_dir,
                BrowserTarget::idle(&case.data_dir)
            )
            .layout(),
            l
        );
    }

    #[test]
    fn create_dirs_makes_every_mount() {
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path().join(&FX.layout.created_root));
        l.create_dirs().unwrap();
        for d in [
            l.logs_dir(),
            l.pi_home(),
            l.pi_workspace(),
            l.hermes_data(),
            l.hermes_workspace(),
        ] {
            assert!(d.is_dir(), "{} missing", d.display());
        }
        l.create_dirs().unwrap(); // idempotent
    }

    #[test]
    fn create_dirs_keeps_the_permission_store_private() {
        let case = &FX.layout;
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path().join(&case.created_root));
        l.create_dirs().unwrap();
        let dir = l.permissions_dir();
        assert!(dir.is_dir());
        assert_eq!(l.permissions_db().parent(), Some(dir.as_path()));
        assert!(
            !l.permissions_db().exists(),
            "the store creates its own file"
        );
        for mount in l.runtime_folders() {
            assert!(!dir.starts_with(&mount), "{} is mounted", dir.display());
            assert!(!mount.starts_with(&dir), "{} holds a mount", dir.display());
        }
        for kind in RuntimeKind::ALL {
            assert!(!dir.starts_with(l.runtime_dir(kind)));
        }
        assert_ne!(l.permissions_db(), l.db());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let bits = |text: &str| u32::from_str_radix(text, 8).unwrap();
            let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(), bits(&case.private_dir_mode));
            let loose = std::fs::Permissions::from_mode(bits(&case.loose_dir_mode));
            std::fs::set_permissions(&dir, loose).unwrap();
            assert_eq!(mode(), bits(&case.loose_dir_mode));
            l.create_dirs().unwrap();
            assert_eq!(mode(), bits(&case.private_dir_mode));
        }
    }

    #[test]
    fn lock_refuses_a_second_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path());
        let first = l.lock().unwrap();
        let err = l.lock().unwrap_err();
        assert!(err.to_string().contains("in use"), "{err:#}");
        drop(first);
        let again = l.lock().unwrap();
        assert_eq!(again.path(), l.lock_file());
    }

    #[test]
    fn a_dropped_lock_is_free_while_a_child_still_holds_a_copy_of_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path());
        let first = l.lock().unwrap();
        let _copy = first.file.try_clone().unwrap();
        drop(first);
        l.lock().unwrap();
    }

    #[test]
    fn secret_key_round_trips_with_mode_0600() {
        let case = &FX.secret_key;
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path().join(&case.created_root));
        let created = l.load_or_create_secret_key().unwrap();
        let loaded = l.load_or_create_secret_key().unwrap();
        assert_eq!(created.to_bytes(), loaded.to_bytes());

        let text = std::fs::read_to_string(l.secret_key()).unwrap();
        assert_eq!(text.len(), case.hex_chars);
        assert_eq!(text, HEXLOWER.encode(&created.to_bytes()));
        let uppercase = parse_secret_key(&l.secret_key(), &text.to_ascii_uppercase()).unwrap();
        assert_eq!(uppercase.to_bytes(), created.to_bytes());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(l.secret_key())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, u32::from_str_radix(&case.mode, 8).unwrap());
        }

        let id = host_id(&loaded);
        assert_eq!(id.len(), case.hex_chars);
        assert_eq!(id, created.public().to_string());
        assert_eq!(id.parse::<iroh::EndpointId>().unwrap(), created.public());
        assert_eq!(Some(short_id(&id)), id.get(..case.short_id_chars));
    }

    #[test]
    fn concurrent_first_launches_share_one_complete_key() {
        let case = &FX.secret_key;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(&case.file);
        let interrupted = tmp.path().join(&case.interrupted.file);
        std::fs::write(&interrupted, &case.interrupted.content).unwrap();
        for _ in 0..case.rounds {
            let _ = std::fs::remove_file(&path);
            let barrier = std::sync::Barrier::new(case.launchers);
            let keys: Vec<_> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..case.launchers)
                    .map(|_| {
                        s.spawn(|| {
                            barrier.wait();
                            load_or_create_secret_key(&path).unwrap().to_bytes()
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            assert!(keys.iter().all(|k| *k == keys[0]));
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(HEXLOWER.decode(text.as_bytes()).unwrap(), keys[0]);
        }
        let mut names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [case.interrupted.file.clone(), case.file.clone()]);
    }

    #[test]
    fn a_stale_secret_key_tmp_is_not_published() {
        let case = &FX.secret_key;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(&case.file);
        let stale = tmp.path().join(&case.stale.file);
        let stale_bytes = &case.stale.content;
        std::fs::write(&stale, stale_bytes).unwrap();

        let created = load_or_create_secret_key(&path).unwrap();
        let loaded = load_or_create_secret_key(&path).unwrap();
        assert_eq!(created.to_bytes(), loaded.to_bytes());
        assert_ne!(&HEXLOWER.encode(&created.to_bytes()), stale_bytes);
        assert_eq!(&std::fs::read_to_string(&stale).unwrap(), stale_bytes);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            HEXLOWER.encode(&created.to_bytes())
        );

        let mut names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [case.stale.file.clone(), case.file.clone()]);
    }

    #[test]
    fn bad_secret_key_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(&FX.secret_key.file);
        for bad in &FX.secret_key.invalid {
            std::fs::write(&path, bad).unwrap();
            assert!(load_or_create_secret_key(&path).is_err(), "{bad:?}");
        }
    }
}
