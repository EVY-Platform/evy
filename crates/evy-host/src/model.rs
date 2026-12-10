//! Local model manager: the shared Ollama service (owner: Task 3).
//!
//! - Ollama is **one shared local service that EVY never stops**: two hosts on one Mac share it.
//! - On start: `GET /api/version`. If Ollama is not running, find the binary
//!   ([`OllamaConfig::binary_candidates`]) and spawn `ollama serve` **detached** (own session, e.g.
//!   `process_group(0)` or `pre_exec(libc::setsid)`; output to `logs/ollama.log`) with
//!   `OLLAMA_CONTEXT_LENGTH=65536`. If two hosts race, the loser's `serve` fails to bind and exits;
//!   both then find the winner through the retried version check (poll up to
//!   [`OllamaConfig::start_timeout`]). `ModelStatus::managed` records whether this host started it.
//! - If [`MODEL_NAME`] is missing from `/api/tags`, `POST /api/pull` (streams NDJSON progress) and
//!   report `ModelState::Pulling`.
//! - Poll `/api/ps` every [`OllamaConfig::poll_interval`] for loaded state, runner and context
//!   length. (The engine, which knows the selected runtime, logs the warning when the served
//!   context is below [`CONTEXT_LENGTH`] while Hermes is selected.)
//! - Ollama missing entirely → `ModelState::Failed("Ollama is not installed")`; the app still opens.
//! - HTTP client: `reqwest` (json + stream, rustls).

#![allow(unused_variables, dead_code)] // stub: remove when implemented

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;

use crate::api::{LogSink, ModelState, ModelStatus};
use crate::config::DataLayout;

/// Ollama's default local endpoint (OpenAI-compatible API under `/v1`).
pub const OLLAMA_ENDPOINT: &str = "http://127.0.0.1:11434";
/// The one model both runtimes use.
pub const MODEL_NAME: &str = "qwen3.5:2b-mlx";
/// Context length EVY asks Ollama to serve (Hermes refuses windows below 64K).
pub const CONTEXT_LENGTH: u64 = 65_536;

/// The engine's view of the model service. Real: [`OllamaManager`]; tests: [`NoopModelManager`].
#[async_trait]
pub trait ModelManager: Send + Sync {
    /// Begin managing in the background (spawns tokio tasks, so call it inside a tokio runtime)
    /// and return immediately. Progress and state are published through [`ModelManager::status`].
    /// Called once, at engine startup.
    fn start(&self, log: LogSink);

    /// Current status; changes are published on every state transition and `/api/ps` poll.
    fn status(&self) -> watch::Receiver<ModelStatus>;

    /// Stop background polling. Never stops Ollama.
    async fn shutdown(&self);
}

/// Settings for [`OllamaManager`]. Tests point `endpoint` at an in-test HTTP server and clear
/// `binary_candidates` so no real Ollama is ever spawned.
#[derive(Clone, Debug)]
pub struct OllamaConfig {
    /// Base URL without trailing slash, e.g. [`OLLAMA_ENDPOINT`].
    pub endpoint: String,
    pub model: String,
    /// Sent as `OLLAMA_CONTEXT_LENGTH` when this host spawns `ollama serve`.
    pub context_length: u64,
    /// Tried in order when Ollama is not running; the first existing file wins.
    pub binary_candidates: Vec<PathBuf>,
    /// stdout/stderr of a spawned `ollama serve`.
    pub log_path: PathBuf,
    pub poll_interval: Duration,
    /// How long to wait for `/api/version` after spawning `ollama serve`.
    pub start_timeout: Duration,
}

impl OllamaConfig {
    /// Production settings for a host data dir.
    pub fn for_host(layout: &DataLayout) -> Self {
        OllamaConfig {
            endpoint: OLLAMA_ENDPOINT.to_string(),
            model: MODEL_NAME.to_string(),
            context_length: CONTEXT_LENGTH,
            binary_candidates: default_binary_candidates(),
            log_path: layout.ollama_log(),
            poll_interval: Duration::from_secs(5),
            start_timeout: Duration::from_secs(15),
        }
    }
}

/// `EVY_OLLAMA`, then every `PATH` entry, then `/opt/homebrew/bin/ollama`, `/usr/local/bin/ollama`.
pub fn default_binary_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var_os("EVY_OLLAMA") {
        out.push(PathBuf::from(p));
    }
    if let Some(path) = std::env::var_os("PATH") {
        out.extend(std::env::split_paths(&path).map(|d| d.join("ollama")));
    }
    out.push(PathBuf::from("/opt/homebrew/bin/ollama"));
    out.push(PathBuf::from("/usr/local/bin/ollama"));
    out
}

/// Real manager for the shared Ollama service.
pub struct OllamaManager {
    // stub: config, status sender, background task handles.
    config: OllamaConfig,
}

impl OllamaManager {
    pub fn new(config: OllamaConfig) -> Self {
        todo!("Task 3")
    }
}

#[async_trait]
impl ModelManager for OllamaManager {
    fn start(&self, log: LogSink) {
        todo!("Task 3")
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        todo!("Task 3")
    }

    async fn shutdown(&self) {
        todo!("Task 3")
    }
}

/// A manager that touches nothing and reports `Ready` with [`MODEL_NAME`] (engine tests).
pub struct NoopModelManager {
    tx: watch::Sender<ModelStatus>,
}

impl NoopModelManager {
    pub fn new() -> Self {
        let status = ModelStatus {
            state: ModelState::Ready,
            loaded: true,
            ..ModelStatus::default()
        };
        NoopModelManager {
            tx: watch::Sender::new(status),
        }
    }
}

impl Default for NoopModelManager {
    fn default() -> Self {
        NoopModelManager::new()
    }
}

#[async_trait]
impl ModelManager for NoopModelManager {
    fn start(&self, _log: LogSink) {}

    fn status(&self) -> watch::Receiver<ModelStatus> {
        self.tx.subscribe()
    }

    async fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dependency graph has two rustls crypto providers (iroh: ring, reqwest: aws-lc-rs);
    /// reqwest must still build a client without a process-wide default being installed.
    #[test]
    fn reqwest_client_builds() {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
    }

    #[tokio::test]
    async fn noop_manager_reports_ready() {
        let m = NoopModelManager::new();
        m.start(LogSink::discard());
        let s = m.status().borrow().clone();
        assert_eq!(s.state, ModelState::Ready);
        assert_eq!(s.model, MODEL_NAME);
        m.shutdown().await;
    }

    #[test]
    fn host_config_points_at_the_data_dir() {
        let c = OllamaConfig::for_host(&DataLayout::new("/d"));
        assert_eq!(c.endpoint, OLLAMA_ENDPOINT);
        assert_eq!(c.context_length, CONTEXT_LENGTH);
        assert_eq!(c.log_path, std::path::Path::new("/d/logs/ollama.log"));
        assert!(
            c.binary_candidates
                .contains(&PathBuf::from("/opt/homebrew/bin/ollama"))
        );
    }
}
