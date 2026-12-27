//! The data folder: where each file goes ([`DataLayout`]), the single-process lock and the secret
//! key.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use data_encoding::{HEXLOWER, HEXLOWER_PERMISSIVE};
use evy_contracts::runtime_names::RuntimeKind;
use iroh::SecretKey;

use crate::disk::sync_dir;
use crate::fresh::secret;

struct LayoutNames {
    lock: &'static str,
    secret_key: &'static str,
    db: &'static str,
    local_file: &'static str,
    sync_addr: &'static str,
    models: &'static str,
    logs: &'static str,
    host_log: &'static str,
    ollama_log: &'static str,
    runtimes: &'static str,
    /// Below `runtimes`.
    pinned_installs: &'static str,
    pi_home: &'static str,
    hermes_data: &'static str,
    workspace: &'static str,
    permissions: &'static str,
    permissions_db: &'static str,
    hooks: &'static str,
    system_installs: &'static str,
}

static LAYOUT: LayoutNames = LayoutNames {
    lock: "host.lock",
    secret_key: "secret.key",
    db: "evy.db",
    local_file: "local.json",
    sync_addr: "sync.addr",
    models: "models.json",
    logs: "logs",
    host_log: "host.log",
    ollama_log: "ollama.log",
    runtimes: "runtimes",
    pinned_installs: "installs",
    pi_home: "home",
    hermes_data: "data",
    workspace: "workspace",
    permissions: "permissions",
    permissions_db: "permissions.sqlite3",
    hooks: "hooks",
    system_installs: "install",
};

/// The files and folders below the data folder. The runtimes' own files are named in
/// `config/runtimes/`, and the classifier's folder in `config/host.json`.
///
/// ```text
/// host.lock                     single-process lock
/// secret.key                    Iroh secret key, 32 raw bytes hex-encoded, mode 0600
/// evy.db                        SQLite
/// local.json                    what must be readable without the stores: my drafts and my stops
/// sync.addr                     bound sync socket addresses (written by the engine)
/// models.json                   which model each layer asks, when I chose one (the Tools panel writes it)
/// logs/host.log                 engine log
/// logs/ollama.log               output of an `ollama serve` this host spawned
/// logs/hermes-gateway.log       output of the Hermes gateway
/// runtimes/installs/            pinned copies of the runtimes, removed: nothing runs them
/// runtimes/pi/home/             pi-acp's HOME; Pi's settings and sessions are in agent/ below it
/// runtimes/pi/workspace/        Pi's working folder and session cwd
/// runtimes/pi/start-pi.sh       starts Pi for pi-acp with the owner's environment
/// runtimes/pi/node-for-pi/      the Node.js Pi's own launcher finds: it runs the one EVY checked
/// runtimes/pi/process.json      the running pi-acp process, for cleanup after a crash
/// runtimes/<runtime>/commands.mark   marks the processes a launch's commands start, to end them
/// runtimes/hermes/data/         HERMES_HOME (profile at profiles/evy/)
/// runtimes/hermes/workspace/    Hermes' working folder and session cwd
/// runtimes/hermes/gateway-locks/   the gateway's lock folder
/// runtimes/hermes/gateway.json  the running gateway, for cleanup after a crash
/// permissions/                  owner-only (0700), never inside a runtime folder
/// permissions/permissions.sqlite3   grants, operation records and audit history
/// hooks/evy-hook.ts             EVY's Pi hook, written at every launch and named in Pi's settings
/// hooks/evy-notes.ts            on a Mac, the tools of the Notes app for Pi, with their notes.json and
///                               notes.js
/// classifier/                   the pinned `CatBoost` library
/// install/<tool>/               downloads of an official installer while it runs (see `deps::system`)
/// install/browser-app/          the disk image of a browser while EVY installs it
/// install/install.lock          held meanwhile
/// install/<tool>.condemned.json   a program of EVY's that its installer has to bring up to date
/// runtimes/hermes/dependencies.version   the Hermes whose dependencies EVY installed in data/
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLayout {
    pub(super) root: PathBuf,
}

impl DataLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DataLayout { root: root.into() }
    }

    /// `runtimes/installs/`: pinned copies of the runtimes. Nothing runs from it.
    pub(crate) fn pinned_installs_dir(&self) -> PathBuf {
        (self.root.join(LAYOUT.runtimes)).join(LAYOUT.pinned_installs)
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

    pub(crate) fn models_file(&self) -> PathBuf {
        self.root.join(LAYOUT.models)
    }

    /// `local.json`: read and written while the lock is held.
    pub fn local_file(&self) -> PathBuf {
        self.root.join(LAYOUT.local_file)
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

    /// `hooks/`: EVY's Pi extensions, written at every launch.
    pub fn hooks_dir(&self) -> PathBuf {
        self.root.join(LAYOUT.hooks)
    }

    /// `install/`: what an install keeps while it runs.
    pub(crate) fn install_work_dir(&self) -> PathBuf {
        self.root.join(LAYOUT.system_installs)
    }

    /// `install/<tool>/`: exists while `tool`'s official installer runs.
    pub(crate) fn system_install_dir(&self, tool: &str) -> PathBuf {
        self.install_work_dir().join(tool)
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
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, evy_contracts::FILES.private_dir_mode);
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(evy_contracts::FILES.private_dir_mode);
        std::fs::set_permissions(dir, mode)
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

/// Another holder has the [`HostLock`] at this path.
#[derive(Debug)]
pub(crate) struct InUse(PathBuf);

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "this data dir is in use by another EVY host ({})",
            self.0.display()
        )
    }
}

impl std::error::Error for InUse {}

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
            Err(std::fs::TryLockError::WouldBlock) => Err(InUse(path.to_path_buf()).into()),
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
        #[expect(
            clippy::let_underscore_must_use,
            reason = "closing the file still releases the lock once that child has started"
        )]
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
    let tmp = parent.join(format!(".secret.key.{}.tmp", secret()));
    let published = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, evy_contracts::FILES.private_mode);
        let mut f = opts.open(&tmp)?;
        f.write_all(HEXLOWER.encode(&key.to_bytes()).as_bytes())?;
        f.sync_all()?;
        std::fs::hard_link(&tmp, path)
    })();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a leftover is as private as the key and never read, as after a crash here"
    )]
    let _ = std::fs::remove_file(&tmp);
    match published {
        Ok(()) => {
            sync_dir(parent).with_context(|| format!("syncing {}", parent.display()))?;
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

#[cfg(test)]
mod tests;
