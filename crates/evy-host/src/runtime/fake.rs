//! Fake adapter for tests: spawns `evy-fake-agent` as the ACP child.
//!
//! # Import file format (shared with `src/bin/evy-fake-agent.rs`)
//!
//! A session lives in `<state-dir>/<session_id>.json`:
//!
//! ```json
//! {"messages": [{"role": "user", "text": "my code is ZX-4471"},
//!               {"role": "assistant", "text": "Noted."}]}
//! ```
//!
//! `role` is `"user"` or `"assistant"`; messages alternate in canonical order. The fake agent
//! persists its own sessions in the same format (so `session/load` works across restarts) and
//! `session/load` of any id whose file exists in the state dir works, which is how
//! [`RuntimeAdapter::import_history`] imports: write the file (temp + rename), nothing else.
//!
//! The agent is started as
//! `<agent_bin> --state-dir <state_dir> --name <fake-pi|fake-hermes> --chunk-delay-ms <ms>`.
//!
//! # Test knobs
//!
//! Methods on [`FakeAdapter`] only (nothing in the trait or the engine): fail the next
//! `prepare` / N `start`s / `import_history` / `stop`, write a corrupt import (so the following
//! `session/load` fails), hold `prepare` or `stop` until released, run a callback inside `stop`,
//! and read counters and the history of every import attempt.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Notify;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{AcpSettings, Settings};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
};

/// One `import_history` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeImport {
    pub session_id: String,
    pub turns: Vec<HistoryTurn>,
    /// False when the call was made to fail.
    pub ok: bool,
}

type StopHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Knobs {
    fail_prepare: usize,
    fail_start: usize,
    fail_import: usize,
    fail_stop: usize,
    corrupt_import: usize,
    prepare_gate: Option<Arc<Notify>>,
    stop_gate: Option<Arc<Notify>>,
    on_stop: Option<StopHook>,
    imports: Vec<FakeImport>,
    discarded: Vec<String>,
}

pub struct FakeAdapter {
    kind: RuntimeKind,
    state_dir: PathBuf,
    agent_bin: PathBuf,
    chunk_delay_ms: AtomicU64,
    prepares: AtomicUsize,
    starts: AtomicUsize,
    stops: AtomicUsize,
    cleanups: AtomicUsize,
    knobs: Mutex<Knobs>,
    acp: AcpSettings,
}

impl FakeAdapter {
    /// `agent_bin` is the `evy-fake-agent` binary; integration tests pass
    /// `env!("CARGO_BIN_EXE_evy-fake-agent")` (that variable only exists in integration tests,
    /// so the library cannot find the binary on its own).
    pub fn new(
        kind: RuntimeKind,
        state_dir: impl Into<PathBuf>,
        agent_bin: impl Into<PathBuf>,
    ) -> Self {
        FakeAdapter {
            kind,
            state_dir: state_dir.into(),
            agent_bin: agent_bin.into(),
            chunk_delay_ms: AtomicU64::new(2),
            prepares: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            cleanups: AtomicUsize::new(0),
            knobs: Mutex::new(Knobs::default()),
            acp: Settings::defaults().engine().acp.clone(),
        }
    }

    /// Connect with these ACP settings instead of the packaged ones.
    pub fn with_acp(mut self, acp: AcpSettings) -> Self {
        self.acp = acp;
        self
    }

    fn knobs(&self) -> MutexGuard<'_, Knobs> {
        self.knobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `agentInfo.name` of the agents this adapter starts.
    pub fn agent_name(&self) -> String {
        format!("fake-{}", self.kind.as_str())
    }

    /// `<state-dir>/<session_id>.json`.
    pub fn session_file(&self, session_id: &str) -> PathBuf {
        self.state_dir.join(format!("{session_id}.json"))
    }

    /// Delay between streamed chunks for agents started from now on (default 2 ms).
    pub fn set_chunk_delay_ms(&self, ms: u64) {
        self.chunk_delay_ms.store(ms, Ordering::SeqCst);
    }

    pub fn fail_next_prepare(&self) {
        self.knobs().fail_prepare += 1;
    }

    /// Make the next `n` calls to `start` fail.
    pub fn fail_next_starts(&self, n: usize) {
        self.knobs().fail_start += n;
    }

    pub fn fail_next_import(&self) {
        self.knobs().fail_import += 1;
    }

    /// The next `stop` fails (after counting it and running the `on_stop` hook).
    pub fn fail_next_stop(&self) {
        self.knobs().fail_stop += 1;
    }

    /// The next import writes an unreadable session file, so the `session/load` after it fails.
    pub fn corrupt_next_import(&self) {
        self.knobs().corrupt_import += 1;
    }

    /// The next `prepare` waits until the returned gate is notified (`notify_one`).
    pub fn hold_next_prepare(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.knobs().prepare_gate = Some(gate.clone());
        gate
    }

    /// The next `stop` waits until the returned gate is notified (`notify_one`).
    pub fn hold_next_stop(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.knobs().stop_gate = Some(gate.clone());
        gate
    }

    /// Runs inside every `stop` call (e.g. to look at the store at that moment).
    pub fn on_stop(&self, f: impl Fn() + Send + Sync + 'static) {
        self.knobs().on_stop = Some(Arc::new(f));
    }

    pub fn prepares(&self) -> usize {
        self.prepares.load(Ordering::SeqCst)
    }

    /// Calls to `start` (including failed ones).
    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    pub fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }

    pub fn cleanups(&self) -> usize {
        self.cleanups.load(Ordering::SeqCst)
    }

    /// Every `import_history` call so far, in order.
    pub fn imports(&self) -> Vec<FakeImport> {
        self.knobs().imports.clone()
    }

    /// Session ids passed to `discard_session`, in order.
    pub fn discarded(&self) -> Vec<String> {
        self.knobs().discarded.clone()
    }

    /// Pid of the most recently started agent (from `<state-dir>/agent.pid`).
    pub fn agent_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.state_dir.join("agent.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

/// Decrements `n` and returns true if it was positive.
fn take(n: &mut usize) -> bool {
    if *n > 0 {
        *n -= 1;
        true
    } else {
        false
    }
}

#[async_trait]
impl RuntimeAdapter for FakeAdapter {
    fn kind(&self) -> RuntimeKind {
        self.kind
    }

    fn describe(&self) -> RuntimeDescription {
        RuntimeDescription {
            kind: self.kind,
            image: String::new(),
            container: String::new(),
            session_cwd: self.state_dir.display().to_string(),
            versions: [("fake".to_string(), env!("CARGO_PKG_VERSION").to_string())].into(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        self.prepares.fetch_add(1, Ordering::SeqCst);
        progress.report(format!("preparing {}…", self.agent_name()));
        let (fail, gate) = {
            let mut k = self.knobs();
            (take(&mut k.fail_prepare), k.prepare_gate.take())
        };
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if fail {
            bail!("scripted prepare failure");
        }
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("creating {}", self.state_dir.display()))?;
        Ok(())
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if take(&mut self.knobs().fail_start) {
            bail!("scripted start failure");
        }
        let mut cmd = tokio::process::Command::new(&self.agent_bin);
        cmd.arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--name")
            .arg(self.agent_name())
            .arg("--chunk-delay-ms")
            .arg(self.chunk_delay_ms.load(Ordering::SeqCst).to_string());
        let (conn, info) = AcpConnection::spawn(cmd, log, &self.acp).await?;
        Ok(StartedRuntime { conn, info })
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        let (fail, corrupt) = {
            let mut k = self.knobs();
            let fail = take(&mut k.fail_import);
            k.imports.push(FakeImport {
                session_id: session_id.to_owned(),
                turns: turns.to_vec(),
                ok: !fail,
            });
            (fail, take(&mut k.corrupt_import))
        };
        if fail {
            bail!("scripted import failure");
        }
        let body = if corrupt {
            b"{ this is not a session".to_vec()
        } else {
            let messages: Vec<_> = turns
                .iter()
                .flat_map(|t| {
                    [
                        json!({"role": "user", "text": t.user_text}),
                        json!({"role": "assistant", "text": t.assistant_text}),
                    ]
                })
                .collect();
            serde_json::to_vec(&json!({ "messages": messages }))?
        };
        std::fs::create_dir_all(&self.state_dir)?;
        let path = self.session_file(session_id);
        let tmp = path.with_extension("json.import");
        std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("renaming to {}", path.display()))?;
        Ok(())
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        self.knobs().discarded.push(session_id.to_owned());
        let _ = conn.close_session(session_id).await;
        let _ = std::fs::remove_file(self.session_file(session_id));
    }

    async fn stop(&self) -> Result<()> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        let (hook, fail, gate) = {
            let mut k = self.knobs();
            (
                k.on_stop.clone(),
                take(&mut k.fail_stop),
                k.stop_gate.take(),
            )
        };
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if let Some(hook) = hook {
            hook();
        }
        if fail {
            bail!("scripted stop failure");
        }
        Ok(())
    }

    async fn cleanup(&self) -> Result<()> {
        self.cleanups.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
