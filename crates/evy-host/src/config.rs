//! Host configuration, data-directory layout, the single-process lock and the secret key.
//!
//! ```text
//! host.lock                     single-process lock
//! secret.key                    Iroh secret key, 32 raw bytes hex-encoded, mode 0600
//! evy.db                        SQLite
//! sync.addr                     bound sync socket addresses (written by the engine)
//! logs/host.log                 engine log
//! logs/ollama.log               output of an `ollama serve` this host spawned
//! runtimes/pi/home/             → /home/node/.pi
//! runtimes/pi/workspace/        → /workspace
//! runtimes/hermes/data/         → /data   (profile at profiles/evy/)
//! runtimes/hermes/workspace/    → /workspace
//! ```

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use iroh::SecretKey;

use crate::runtime::RuntimeKind;

/// Everything a host needs to start. Built by the desktop CLI (or tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    /// Display name (`--name`), shown in the window title and sent to peers.
    pub name: String,
    /// `--data-dir` / `EVY_DATA_DIR`; see [`HostConfig::default_data_dir`].
    pub data_dir: PathBuf,
    /// Peer host IDs from `--peer` (merged with `settings.peers` by the engine).
    pub peers: Vec<String>,
    /// Static peer addresses from `--peer-addr <id>=<ip:port>` (tests, same-machine runs).
    pub peer_addrs: BTreeMap<String, Vec<SocketAddr>>,
    /// `--runtime`: overrides the saved `selected_runtime` at startup (and is saved).
    pub runtime: Option<RuntimeKind>,
    /// `--no-relay`: no relays and no n0 DNS; mDNS and static addresses only.
    pub no_relay: bool,
    /// `--sync-port`: bind the sync endpoint to this fixed socket address (so a peer on the same
    /// Mac can be given it up front with `--peer-addr`). `None` binds an ephemeral port.
    pub sync_bind: Option<SocketAddr>,
}

impl HostConfig {
    pub fn new(name: impl Into<String>, data_dir: impl Into<PathBuf>) -> Self {
        HostConfig {
            name: name.into(),
            data_dir: data_dir.into(),
            peers: Vec::new(),
            peer_addrs: BTreeMap::new(),
            runtime: None,
            no_relay: false,
            sync_bind: None,
        }
    }

    /// `~/Library/Application Support/EVY/default`.
    pub fn default_data_dir() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/EVY/default")
    }

    pub fn layout(&self) -> DataLayout {
        DataLayout::new(&self.data_dir)
    }
}

/// Parse a `--peer-addr` value: `<host id>=<ip:port>`.
pub fn parse_peer_addr(s: &str) -> Result<(String, SocketAddr)> {
    let (id, addr) = s
        .split_once('=')
        .ok_or_else(|| anyhow!("expected <host id>=<ip:port>, got {s:?}"))?;
    let id = id.trim();
    if id.is_empty() {
        bail!("missing host id in {s:?}");
    }
    let addr: SocketAddr = addr
        .trim()
        .parse()
        .with_context(|| format!("bad socket address in {s:?}"))?;
    Ok((id.to_string(), addr))
}

/// Paths inside a data directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLayout {
    root: PathBuf,
}

impl DataLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DataLayout { root: root.into() }
    }

    pub fn lock_file(&self) -> PathBuf {
        self.root.join("host.lock")
    }

    pub fn secret_key(&self) -> PathBuf {
        self.root.join("secret.key")
    }

    pub fn db(&self) -> PathBuf {
        self.root.join("evy.db")
    }

    pub fn sync_addr(&self) -> PathBuf {
        self.root.join("sync.addr")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn host_log(&self) -> PathBuf {
        self.logs_dir().join("host.log")
    }

    pub fn ollama_log(&self) -> PathBuf {
        self.logs_dir().join("ollama.log")
    }

    /// `runtimes/<kind>/`.
    pub fn runtime_dir(&self, kind: RuntimeKind) -> PathBuf {
        self.root.join("runtimes").join(kind.as_str())
    }

    /// Mounted at `/home/node/.pi`; Pi's config lives in `agent/` below it.
    pub fn pi_home(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi).join("home")
    }

    pub fn pi_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi).join("workspace")
    }

    /// Mounted at `/data`; the `evy` profile lives in `profiles/evy/`.
    pub fn hermes_data(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes).join("data")
    }

    pub fn hermes_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes).join("workspace")
    }

    /// Create the root, `logs/` and every runtime mount directory.
    pub fn create_dirs(&self) -> Result<()> {
        for dir in [
            self.root.clone(),
            self.logs_dir(),
            self.pi_home(),
            self.pi_workspace(),
            self.hermes_data(),
            self.hermes_workspace(),
        ] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(())
    }

    /// Take the single-process lock (`host.lock`). See [`HostLock::acquire`].
    pub fn lock(&self) -> Result<HostLock> {
        HostLock::acquire(&self.lock_file())
    }

    /// Load `secret.key`, or create it (mode 0600) if missing.
    pub fn load_or_create_secret_key(&self) -> Result<SecretKey> {
        load_or_create_secret_key(&self.secret_key())
    }
}

/// One process per data dir: an OS advisory lock on `host.lock` (`File::try_lock`), released when
/// this value is dropped or the process dies.
#[derive(Debug)]
pub struct HostLock {
    _file: File,
    path: PathBuf,
}

impl HostLock {
    /// Fails if another holder (any process, or another `HostLock` in this one) has it.
    pub fn acquire(path: &Path) -> Result<HostLock> {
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
                _file: file,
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
    let bytes =
        hex::decode(text.trim()).with_context(|| format!("{} is not hex", path.display()))?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!("{} must hold 32 bytes", path.display()))?;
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
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(hex::encode(key.to_bytes()).as_bytes())?;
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

/// First 8 chars of a host ID (container names, log prefixes).
pub fn short_id(host_id: &str) -> &str {
    host_id.get(..8).unwrap_or(host_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_paths() {
        let l = DataLayout::new("/d");
        assert_eq!(l.lock_file(), Path::new("/d/host.lock"));
        assert_eq!(l.secret_key(), Path::new("/d/secret.key"));
        assert_eq!(l.db(), Path::new("/d/evy.db"));
        assert_eq!(l.sync_addr(), Path::new("/d/sync.addr"));
        assert_eq!(l.host_log(), Path::new("/d/logs/host.log"));
        assert_eq!(l.ollama_log(), Path::new("/d/logs/ollama.log"));
        assert_eq!(l.pi_home(), Path::new("/d/runtimes/pi/home"));
        assert_eq!(l.pi_workspace(), Path::new("/d/runtimes/pi/workspace"));
        assert_eq!(l.hermes_data(), Path::new("/d/runtimes/hermes/data"));
        assert_eq!(
            l.hermes_workspace(),
            Path::new("/d/runtimes/hermes/workspace")
        );
        assert_eq!(HostConfig::new("A", "/d").layout(), l);
        assert!(
            HostConfig::default_data_dir().ends_with("Library/Application Support/EVY/default")
        );
    }

    #[test]
    fn create_dirs_makes_every_mount() {
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path().join("host"));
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
    fn secret_key_round_trips_with_mode_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let l = DataLayout::new(tmp.path().join("nested"));
        let created = l.load_or_create_secret_key().unwrap();
        let loaded = l.load_or_create_secret_key().unwrap();
        assert_eq!(created.to_bytes(), loaded.to_bytes());

        let text = std::fs::read_to_string(l.secret_key()).unwrap();
        assert_eq!(text.len(), 64);
        assert_eq!(hex::decode(&text).unwrap(), created.to_bytes());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(l.secret_key())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let id = host_id(&loaded);
        assert_eq!(id.len(), 64);
        assert_eq!(id, created.public().to_string());
        assert_eq!(id.parse::<iroh::EndpointId>().unwrap(), created.public());
        assert_eq!(short_id(&id), &id[..8]);
    }

    /// Hosts and `--print-id` racing on a first launch all get the same complete key, and no
    /// temporary file is left behind. A temporary file left by an interrupted launch is ignored.
    #[test]
    fn concurrent_first_launches_share_one_complete_key() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secret.key");
        let interrupted = tmp.path().join(".secret.key.interrupted.tmp");
        std::fs::write(&interrupted, "4f").unwrap();
        for _ in 0..20 {
            let _ = std::fs::remove_file(&path);
            let barrier = std::sync::Barrier::new(8);
            let keys: Vec<_> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..8)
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
            assert_eq!(hex::decode(text).unwrap(), keys[0]);
        }
        let mut names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [".secret.key.interrupted.tmp", "secret.key"]);
    }

    /// A leftover `.secret.key.*.tmp` from a crashed launch is not the key, and does not
    /// stop a new one from being created.
    #[test]
    fn a_stale_secret_key_tmp_is_not_published() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secret.key");
        let stale = tmp.path().join(".secret.key.deadbeef.tmp");
        let stale_bytes = "ab".repeat(32);
        std::fs::write(&stale, &stale_bytes).unwrap();

        let created = load_or_create_secret_key(&path).unwrap();
        let loaded = load_or_create_secret_key(&path).unwrap();
        assert_eq!(created.to_bytes(), loaded.to_bytes());
        assert_ne!(hex::encode(created.to_bytes()), stale_bytes);
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), stale_bytes);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            hex::encode(created.to_bytes())
        );

        let mut names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [".secret.key.deadbeef.tmp", "secret.key"]);
    }

    #[test]
    fn bad_secret_key_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secret.key");
        std::fs::write(&path, "not hex").unwrap();
        assert!(load_or_create_secret_key(&path).is_err());
        std::fs::write(&path, "abcd").unwrap();
        assert!(load_or_create_secret_key(&path).is_err());
    }

    #[test]
    fn peer_addr_parsing() {
        let (id, addr) = parse_peer_addr("abc=127.0.0.1:4000").unwrap();
        assert_eq!(id, "abc");
        assert_eq!(addr, "127.0.0.1:4000".parse().unwrap());
        assert!(parse_peer_addr("abc").is_err());
        assert!(parse_peer_addr("=127.0.0.1:1").is_err());
        assert!(parse_peer_addr("abc=nope").is_err());
    }
}
