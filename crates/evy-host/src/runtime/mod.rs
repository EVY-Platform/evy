//! Agent runtimes (Pi, Hermes, and a fake for tests) behind one [`RuntimeAdapter`] trait.
//!
//! An adapter owns everything runtime-specific: images, containers, config files, history import.
//! The engine owns the ACP connection it gets back from [`RuntimeAdapter::start`] and decides when
//! to create, load or import native sessions (see the plan, section 3).

pub mod docker;
pub mod fake;
pub mod hermes;
pub mod image;
pub mod pi;
pub mod pi_session;
pub mod policy;
pub mod profiles;

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::acp::{AcpConnection, AgentInfo};
use crate::api::LogSink;
use crate::contracts::{RUNTIMES, fill, wire_names};
use crate::record::TurnBody;

pub use fake::FakeAdapter;
pub use hermes::HermesAdapter;
pub use pi::PiAdapter;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeKind {
    Pi,
    Hermes,
}

impl RuntimeKind {
    pub const ALL: [RuntimeKind; 2] = [RuntimeKind::Pi, RuntimeKind::Hermes];

    /// Stable lowercase id (the variant's serde name): settings values,
    /// `runtime_sessions.runtime`, CLI `--runtime`, container suffix.
    pub fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(RuntimeKind, &str); 2]> =
            LazyLock::new(|| wire_names(RuntimeKind::ALL));
        NAMES
            .iter()
            .find_map(|(kind, name)| (*kind == self).then_some(*name))
            .expect("every runtime is named")
    }

    /// Name shown in the UI (`labels` in `config/contracts/runtimes.json`).
    pub fn display_name(self) -> &'static str {
        &RUNTIMES.labels[&self]
    }

    /// The other runtime.
    pub fn other(self) -> RuntimeKind {
        match self {
            RuntimeKind::Pi => RuntimeKind::Hermes,
            RuntimeKind::Hermes => RuntimeKind::Pi,
        }
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl std::str::FromStr for RuntimeKind {
    type Err = anyhow::Error;
    /// Accepts a runtime id ([`RuntimeKind::as_str`]), case-insensitive.
    fn from_str(s: &str) -> Result<Self> {
        let wanted = s.trim().to_ascii_lowercase();
        match RuntimeKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == wanted)
        {
            Some(kind) => Ok(kind),
            None => bail!(
                "unknown runtime {wanted:?} (expected {})",
                RuntimeKind::ALL.map(RuntimeKind::as_str).join(" or ")
            ),
        }
    }
}

/// Container name for a runtime on this host (`container_name` in
/// `config/contracts/runtimes.json`), with a shortened host id so two hosts on one Mac never
/// collide.
pub fn container_name(host_id: &str, kind: RuntimeKind) -> String {
    let short: String = host_id
        .chars()
        .take(RUNTIMES.container_host_chars)
        .collect();
    fill(
        &RUNTIMES.container_name,
        &[("host", &short), ("runtime", kind.as_str())],
    )
}

/// Session ids become file names, so they must fit the runtime's limit and use a safe alphabet.
fn valid_session_id(session_id: &str, max_bytes: usize) -> bool {
    !session_id.is_empty()
        && session_id.len() <= max_bytes
        && !session_id.starts_with('.')
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// One canonical turn handed to [`RuntimeAdapter::import_history`], in canonical order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTurn {
    pub turn_id: String,
    pub user_text: String,
    pub assistant_text: String,
    pub completed_at_ms: i64,
}

impl From<TurnBody> for HistoryTurn {
    fn from(t: TurnBody) -> Self {
        let user_text = match t.scheduled {
            Some(occurrence) => occurrence.prompt_text(&t.user_text),
            None => t.user_text,
        };
        let mut assistant_text = t.assistant_text;
        if !t.tool_activity.is_empty() {
            // Canonical ACP updates may be partial, and a different runtime can use different
            // model tool IDs. Keep each call and its result together as historical data.
            assistant_text.push_str(&RUNTIMES.tool_history_heading);
            assistant_text.push_str(
                &serde_json::to_string(&t.tool_activity).expect("tool activity always serializes"),
            );
        }
        HistoryTurn {
            turn_id: t.id,
            user_text,
            assistant_text,
            completed_at_ms: t.completed_at_ms,
        }
    }
}

/// Write `bytes` to `path` atomically: write `<path>.tmp` (for Pi not `*.jsonl`, so pi-acp never
/// scans it), fsync, rename. Creates the parent directory. Used for the adapters' config and
/// import files.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with(path, bytes, |name| std::fs::File::create(name))
}

/// Write a generated profile containing an ephemeral credential with owner-only permissions.
#[cfg(unix)]
fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    write_atomic_with(path, bytes, |name| {
        match std::fs::remove_file(name) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(crate::contracts::FILES.private_mode)
            .open(name)
    })
}

fn write_atomic_with(
    path: &Path,
    bytes: &[u8],
    open: impl FnOnce(&Path) -> std::io::Result<std::fs::File>,
) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp_name);
    let written = (|| -> std::io::Result<()> {
        let mut f = open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    // Make the rename durable too (best effort).
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Static facts about an adapter, shown in the debug panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDescription {
    pub kind: RuntimeKind,
    /// Docker image tag, e.g. `evy-runtime-pi:1.8.0-69377cb5` (empty for the fake adapter).
    pub image: String,
    /// Container name, e.g. `evy-1a2b3c4d-pi` (empty for the fake adapter).
    pub container: String,
    /// The `cwd` the engine passes to `session/new` and `session/load` (`/workspace` in containers).
    pub session_cwd: String,
    /// Pinned component versions, e.g. `{"pi": "1.8.0", "pi-acp": "69377cb5"}`.
    pub versions: BTreeMap<String, String>,
}

/// Reports human-readable progress steps while an adapter prepares ("building image…").
/// The engine turns each step into `RuntimeState::Preparing { step }`. Cheap to clone.
#[derive(Clone)]
pub struct ProgressSink {
    f: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl ProgressSink {
    pub fn new(f: impl Fn(String) + Send + Sync + 'static) -> Self {
        ProgressSink {
            f: Some(Arc::new(f)),
        }
    }

    /// A sink that drops every step.
    pub fn discard() -> Self {
        ProgressSink { f: None }
    }

    /// A sink plus the receiving end, for tests and for the engine loop.
    pub fn channel() -> (Self, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            ProgressSink::new(move |s| {
                let _ = tx.send(s);
            }),
            rx,
        )
    }

    pub fn report(&self, step: impl Into<String>) {
        if let Some(f) = &self.f {
            f(step.into());
        }
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}

/// What [`RuntimeAdapter::start`] returns: a connected, initialized ACP connection.
pub struct StartedRuntime {
    pub conn: AcpConnection,
    pub info: AgentInfo,
}

#[async_trait]
pub trait RuntimeAdapter: Send + Sync {
    fn kind(&self) -> RuntimeKind;

    /// Image tag, container name, session cwd, pinned versions.
    fn describe(&self) -> RuntimeDescription;

    /// Build the image if missing and write config files. Safe while another runtime is serving.
    async fn prepare(&self, progress: &ProgressSink) -> Result<()>;

    /// Start containers/processes and return a connected, initialized ACP connection.
    async fn start(&self, log: LogSink) -> Result<StartedRuntime>;

    /// Create a brand-new native session holding `turns` under `session_id` (a fresh `evy-<uuid>`
    /// chosen by the engine for every attempt). The engine then calls `session/load` and saves the
    /// mapping only if that succeeds.
    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()>;

    /// Best-effort removal of a native session the engine no longer maps (old import). Never fails
    /// the turn.
    async fn discard_session(&self, conn: &AcpConnection, session_id: &str);

    /// Graceful stop. The caller has already cancelled any active turn and dropped the connection.
    async fn stop(&self) -> Result<()>;

    /// Remove leftovers from a previous crash (named containers). Called at startup.
    async fn cleanup(&self) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `config/fixtures/host/runtime.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        kind_spellings: KindSpellings,
        host_id: String,
        container_names: BTreeMap<RuntimeKind, String>,
        atomic_write: AtomicWrite,
        progress: Progress,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct KindSpellings {
        capitalised: String,
        unknown: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AtomicWrite {
        path: String,
        first: String,
        second: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Progress {
        reported: String,
        discarded: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/runtime.json"
        ))
        .unwrap()
    });

    #[test]
    fn kind_strings() {
        for k in RuntimeKind::ALL {
            assert_eq!(k.as_str().parse::<RuntimeKind>().unwrap(), k);
            assert_eq!(
                serde_json::to_value(k).unwrap(),
                serde_json::json!(k.as_str())
            );
            assert_eq!(k.other().other(), k);
        }
        let spellings = &FX.kind_spellings;
        assert_eq!(
            spellings.capitalised.parse::<RuntimeKind>().unwrap(),
            RuntimeKind::Hermes
        );
        assert!(spellings.unknown.parse::<RuntimeKind>().is_err());
    }

    #[test]
    fn container_names() {
        assert_eq!(FX.container_names.len(), RuntimeKind::ALL.len());
        for (kind, want) in &FX.container_names {
            assert_eq!(&container_name(&FX.host_id, *kind), want);
        }
    }

    #[test]
    fn write_atomic_creates_parent_and_leaves_no_tmp() {
        let w = &FX.atomic_write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(&w.path);
        write_atomic(&path, w.first.as_bytes()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), w.first);
        write_atomic(&path, w.second.as_bytes()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), w.second);
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![path.file_name().unwrap().to_owned()]);
    }

    #[test]
    fn progress_channel() {
        let p = &FX.progress;
        let (sink, mut rx) = ProgressSink::channel();
        sink.report(p.reported.clone());
        ProgressSink::discard().report(p.discarded.clone());
        assert_eq!(rx.try_recv().unwrap(), p.reported);
        assert!(rx.try_recv().is_err());
    }
}
