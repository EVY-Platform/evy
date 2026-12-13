//! Local model manager: the shared Ollama service (owner: Task 3).
//!
//! - Ollama is **one shared local service that EVY never stops**: two hosts on one Mac share it.
//! - The origin, model, context and timings come from [`crate::config::Settings`]
//!   (`config/model.json`, overridable with `EVY_OLLAMA_URL`, `EVY_MODEL` and
//!   `EVY_OLLAMA_CONTEXT_LENGTH`).
//! - On start: `GET /api/version`. If a **local** Ollama (loopback, http) is not running, find
//!   the binary ([`OllamaConfig::binary_candidates`]) and spawn `ollama serve` **detached** (own
//!   session via `setsid`, output appended to `logs/ollama.log`) with the configured context and
//!   listen address. If two hosts race, the loser's `serve` fails to bind and exits; both then
//!   find the winner through the retried version check. `ModelStatus::managed` records whether
//!   this host started it.
//! - If the model is missing from `/api/tags`, a local Ollama gets `POST /api/pull` (streams NDJSON
//!   progress, reported as `ModelState::Pulling`).
//! - Any other origin is **externally managed**: probed only. EVY never spawns, pulls into or
//!   follows a redirect away from it; an unreachable service or a missing model is reported.
//! - Poll `/api/ps` every poll interval for loaded state, runner and context length. (The engine,
//!   which knows the selected runtime, logs the warning when the served context is below the
//!   configured one while Hermes is selected.)
//! - If Ollama stops answering, the status leaves `Ready` and the manager goes back to the start
//!   (spawning `ollama serve` again if it can) after one poll interval.
//! - Ollama missing entirely → `ModelState::Failed("Ollama is not installed")`; the app still opens.
//! - HTTP client: `reqwest` (json + stream, rustls).
//!
//! Endpoint shapes this relies on (checked against Ollama 0.40.21):
//!
//! ```text
//! GET  /api/version → {"version":"0.40.21"}
//! GET  /api/tags    → {"models":[{"name":"qwen3.5:2b-mlx","model":"qwen3.5:2b-mlx",…,
//!                                 "details":{…,"runner":"mlx"}}]}
//! GET  /api/ps      → {"models":[{"name":"qwen3.5:2b-mlx","model":"qwen3.5:2b-mlx",…,
//!                                 "context_length":32768,"runner":"mlx"}]}   (empty when unloaded)
//! POST /api/pull {"model":…,"stream":true} → 200, NDJSON lines:
//!      {"status":"pulling manifest"}
//!      {"status":"pulling <digest>","digest":"sha256:…","total":N,"completed":M}
//!      {"status":"success"}           or, still with HTTP 200:   {"error":"…"}
//! ```

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use futures::StreamExt as _;
use serde::Deserialize;
use tokio::process::Child;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::api::{LogSink, ModelState, ModelStatus};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::{DataLayout, ModelTiming, Settings};
use crate::contracts::OLLAMA;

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

/// Settings for [`OllamaManager`]. Tests point `origin` at an in-test HTTP server and clear
/// `binary_candidates` so no real Ollama is ever spawned.
#[derive(Clone, Debug)]
pub struct OllamaConfig {
    /// Where EVY's own requests go, and whether EVY may start and pull into it.
    pub origin: OllamaOrigin,
    /// The model both runtimes use.
    pub model: String,
    /// Sent to a spawned `ollama serve` (as [`OllamaConfig::context_variable`]).
    pub context_length: u64,
    /// Tried in order when a local Ollama is not running; the first existing file wins.
    pub binary_candidates: Vec<PathBuf>,
    /// stdout/stderr of a spawned `ollama serve`.
    pub log_path: PathBuf,
    /// `timing.pull_idle_timeout` is the HTTP client's read timeout: a pull that receives nothing
    /// (response headers included) for that long is stalled. The short calls also have their
    /// own, tighter total timeout.
    pub timing: ModelTiming,
    pub serve_args: Vec<String>,
    pub context_variable: String,
    pub host_variable: String,
    pub use_proxy: bool,
    pub log_source: String,
    pub not_installed: String,
}

impl OllamaConfig {
    /// Production settings for a host data dir.
    pub fn for_host(settings: &Settings, layout: &DataLayout) -> Self {
        let m = settings.model();
        OllamaConfig {
            origin: m.ollama().clone(),
            model: m.id().to_owned(),
            context_length: m.ollama_context(),
            binary_candidates: m.binary_candidates().to_vec(),
            log_path: layout.ollama_log(),
            timing: m.timing(),
            serve_args: m.serve_args().to_vec(),
            context_variable: m.context_variable().to_owned(),
            host_variable: m.host_variable().to_owned(),
            use_proxy: m.use_proxy(),
            log_source: m.log_source().to_owned(),
            not_installed: m.not_installed().to_owned(),
        }
    }

    /// The origin EVY reports in the snapshot.
    pub fn endpoint(&self) -> String {
        self.origin.base()
    }
}

/// The first candidate that is an existing file.
fn locate_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

/// Real manager for the shared Ollama service.
pub struct OllamaManager {
    config: OllamaConfig,
    tx: watch::Sender<ModelStatus>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl OllamaManager {
    pub fn new(config: OllamaConfig) -> Self {
        let status = ModelStatus::new(config.endpoint(), config.model.clone());
        OllamaManager {
            config,
            tx: watch::Sender::new(status),
            task: Mutex::new(None),
        }
    }
}

#[async_trait]
impl ModelManager for OllamaManager {
    fn start(&self, log: LogSink) {
        let mut task = self.task.lock().unwrap();
        if task.is_some() {
            log.warn(&self.config.log_source, "model manager already started");
            return;
        }
        let worker = Worker {
            config: self.config.clone(),
            tx: self.tx.clone(),
            log,
            http: http_client(&self.config),
            tag_runner: None,
            last_error: None,
            pull_failed: false,
            child: None,
        };
        *task = Some(tokio::spawn(worker.run()));
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        self.tx.subscribe()
    }

    async fn shutdown(&self) {
        // Dropping the worker drops any `Child` handle without killing it: Ollama keeps running.
        let task = self.task.lock().unwrap().take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

/// The read timeout (`pull_idle_timeout`) applies from the start of a request until its headers
/// arrive, then between body chunks (it restarts whenever data arrives). Redirects are followed
/// only within the same origin.
fn http_client(config: &OllamaConfig) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(config.timing.connect_timeout)
        .read_timeout(config.timing.pull_idle_timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let same_origin = attempt
                .previous()
                .last()
                .is_some_and(|previous| previous.origin() == attempt.url().origin());
            if same_origin {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }));
    let builder = if config.use_proxy {
        builder
    } else {
        builder.no_proxy()
    };
    builder.build().expect("reqwest client")
}

/// The background task: bring Ollama up, then poll it until it goes away, then start over.
struct Worker {
    config: OllamaConfig,
    tx: watch::Sender<ModelStatus>,
    log: LogSink,
    http: reqwest::Client,
    /// Runner from `/api/tags` (`details.runner`), shown before the model is loaded.
    tag_runner: Option<String>,
    /// The previous attempt's failure (`None` once Ollama is up): a failure is logged only when it
    /// differs from the previous one, so a retry every poll interval does not repeat it.
    last_error: Option<String>,
    /// The previous attempt's pull failed: the retry downloads without logging the download notice
    /// and progress again (the status still shows the progress).
    pull_failed: bool,
    /// The `ollama serve` this host started, while it runs. Kept across retries (a failed pull, a
    /// missed `/api/ps`), so the status keeps saying this host manages it. Dropping it never stops
    /// Ollama (`kill_on_drop(false)`).
    child: Option<Child>,
}

impl Worker {
    async fn run(mut self) {
        let mut first = true;
        loop {
            match self.bring_up(first).await {
                Ok(()) => {
                    self.last_error = None;
                    self.pull_failed = false;
                    self.poll().await;
                }
                Err(message) => {
                    if self.last_error.as_ref() != Some(&message) {
                        self.log.error(&self.config.log_source, &message);
                    }
                    self.last_error = Some(message.clone());
                    self.update(|s| {
                        s.state = ModelState::Failed(message);
                        s.loaded = false;
                        s.context_length = None;
                    });
                }
            }
            first = false;
            tokio::time::sleep(self.config.timing.poll_interval).await;
        }
    }

    fn update(&self, f: impl FnOnce(&mut ModelStatus)) {
        self.tx.send_if_modified(|s| {
            let before = s.clone();
            f(s);
            *s != before
        });
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.config.endpoint())
    }

    fn external(&self) -> bool {
        self.config.origin.management() == OllamaManagement::External
    }

    /// Whether the `ollama serve` this host started is still running; forgets it once it exited.
    fn owns_ollama(&mut self) -> bool {
        let Some(child) = &mut self.child else {
            return false;
        };
        let Ok(Some(status)) = child.try_wait() else {
            return true;
        };
        self.log.info(
            &self.config.log_source,
            format!("the ollama serve this host started exited ({status})"),
        );
        self.child = None;
        false
    }

    /// Make sure Ollama answers and has the model. Keeps [`Worker::child`] up to date.
    /// Errors are the `ModelState::Failed` text.
    async fn bring_up(&mut self, first: bool) -> Result<(), String> {
        if first {
            self.update(|s| s.state = ModelState::Checking);
        }
        // The serve this host started may have exited since the last attempt: publish that before
        // anything below can fail.
        let managed = self.owns_ollama();
        self.update(|s| s.managed = managed);
        match self.version().await {
            Ok(version) => {
                if first {
                    self.log.info(
                        &self.config.log_source,
                        format!("Ollama {version} is running at {}", self.config.endpoint()),
                    );
                }
                let managed = self.owns_ollama();
                self.update(|s| {
                    s.version = Some(version);
                    s.managed = managed;
                });
            }
            Err(err) => {
                if self.external() {
                    // Never start or reconfigure a service EVY does not manage.
                    return Err(format!(
                        "Ollama at {} is unavailable: {err:#}",
                        self.config.endpoint()
                    ));
                }
                let Some(binary) = locate_binary(&self.config.binary_candidates) else {
                    return Err(self.config.not_installed.clone());
                };
                self.log.info(
                    &self.config.log_source,
                    format!(
                        "Ollama is not answering ({err:#}); starting {} serve",
                        binary.display()
                    ),
                );
                self.update(|s| s.state = ModelState::Starting);
                let mut child = spawn_serve(&self.config, &binary)
                    .map_err(|e| format!("Could not start Ollama: {e:#}"))?;
                let version = self.wait_for_version(&mut child).await?;
                // Ours only if our `serve` is still alive; a loser of a start race exits on bind.
                let ours = matches!(child.try_wait(), Ok(None));
                if ours {
                    self.log.info(
                        &self.config.log_source,
                        format!(
                            "started Ollama {version} (pid {}, context {}, log {})",
                            child.id().unwrap_or_default(),
                            self.config.context_length,
                            self.config.log_path.display()
                        ),
                    );
                    self.child = Some(child);
                } else {
                    self.log.info(
                        &self.config.log_source,
                        format!("using Ollama {version} started by someone else"),
                    );
                }
                let managed = self.owns_ollama();
                self.update(|s| {
                    s.version = Some(version);
                    s.managed = managed;
                });
            }
        }
        self.ensure_model().await?;
        let runner = self.tag_runner.clone();
        self.update(|s| {
            s.state = ModelState::Ready;
            if !s.loaded {
                s.runner = runner;
            }
        });
        Ok(())
    }

    async fn version(&self) -> Result<String> {
        let v: VersionResponse = self.get_json(&OLLAMA.paths.version).await?;
        Ok(v.version)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self
            .http
            .get(self.url(path))
            .timeout(self.config.timing.request_timeout)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()
            .with_context(|| format!("GET {path}"))?;
        resp.json()
            .await
            .with_context(|| format!("parsing GET {path}"))
    }

    /// Poll `/api/version` until it answers or `start_timeout` passes. Our own `serve` exiting is
    /// not an error: another host may have won the start race and is about to answer.
    async fn wait_for_version(&self, child: &mut Child) -> Result<String, String> {
        let deadline = Instant::now() + self.config.timing.start_timeout;
        let mut exit_logged = false;
        loop {
            if let Ok(version) = self.version().await {
                return Ok(version);
            }
            if !exit_logged && let Ok(Some(status)) = child.try_wait() {
                exit_logged = true;
                self.log.info(
                    &self.config.log_source,
                    format!(
                        "ollama serve exited ({status}); waiting in case another host started Ollama"
                    ),
                );
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Ollama did not start within {} s (see {})",
                    self.config.timing.start_timeout.as_secs(),
                    self.config.log_path.display()
                ));
            }
            tokio::time::sleep(self.config.timing.start_poll).await;
        }
    }

    async fn ensure_model(&mut self) -> Result<(), String> {
        let model = self.config.model.clone();
        let tags: TagsResponse = self
            .get_json(&OLLAMA.paths.tags)
            .await
            .map_err(|e| format!("Could not list Ollama models: {e:#}"))?;
        if let Some(found) = tags.find(&model) {
            self.tag_runner = found.details.as_ref().and_then(|d| d.runner.clone());
            return Ok(());
        }
        if self.external() {
            return Err(format!(
                "{model} is not available at {}; EVY only downloads models into a local Ollama",
                self.config.endpoint()
            ));
        }
        let quiet = self.pull_failed;
        if !quiet {
            self.log.info(
                &self.config.log_source,
                format!("{model} is missing; downloading it"),
            );
        }
        let pulled = self.pull(quiet).await;
        self.pull_failed = pulled.is_err();
        pulled.map_err(|e| format!("Could not download {model}: {e:#}"))?;
        let tags: TagsResponse = self
            .get_json(&OLLAMA.paths.tags)
            .await
            .map_err(|e| format!("Could not list Ollama models: {e:#}"))?;
        let found = tags
            .find(&model)
            .ok_or_else(|| format!("Could not download {model}: missing after the pull"))?;
        self.tag_runner = found.details.as_ref().and_then(|d| d.runner.clone());
        self.log.info(
            &self.config.log_source,
            format!("{} downloaded", self.config.model),
        );
        Ok(())
    }

    /// `POST /api/pull`, publishing every progress line as `ModelState::Pulling`. `quiet` (a retry
    /// during the same outage) leaves status changes out of the log.
    async fn pull(&self, quiet: bool) -> Result<()> {
        let path = &OLLAMA.paths.pull;
        let resp = self
            .http
            .post(self.url(path))
            .json(&serde_json::json!({ "model": self.config.model, "stream": OLLAMA.pull_stream }))
            .send()
            .await
            .map_err(|e| self.pull_error(e, &format!("POST {path}")))?
            .error_for_status()
            .with_context(|| format!("POST {path}"))?;
        let mut body = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut last_status = String::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| self.pull_error(e, "reading pull progress"))?;
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                if self.pull_line(&line, &mut last_status, quiet)? {
                    return Ok(());
                }
            }
        }
        if !buf.is_empty() && self.pull_line(&buf, &mut last_status, quiet)? {
            return Ok(());
        }
        bail!("the pull ended without success (last status: {last_status:?})")
    }

    /// The client's read timeout firing during a pull means Ollama sent nothing for
    /// `pull_idle_timeout` (a connect timeout is reported as is).
    fn pull_error(&self, e: reqwest::Error, what: &str) -> anyhow::Error {
        if e.is_timeout() && !e.is_connect() {
            let idle = self.config.timing.pull_idle_timeout.as_secs();
            anyhow!("no progress for {idle} s")
        } else {
            anyhow::Error::new(e).context(what.to_owned())
        }
    }

    /// Handle one NDJSON progress line. `Ok(true)` on `success`.
    fn pull_line(&self, line: &[u8], last_status: &mut String, quiet: bool) -> Result<bool> {
        let line = line.trim_ascii();
        if line.is_empty() {
            return Ok(false);
        }
        let p: PullProgress = serde_json::from_slice(line).context("parsing pull progress")?;
        if let Some(error) = p.error {
            return Err(anyhow!(error));
        }
        let status = p.status.unwrap_or_default();
        if status == OLLAMA.pull_success {
            return Ok(true);
        }
        if status != *last_status {
            if !quiet {
                self.log
                    .info(&self.config.log_source, format!("pull: {status}"));
            }
            last_status.clone_from(&status);
        }
        self.update(|s| {
            s.state = ModelState::Pulling {
                status,
                completed: p.completed,
                total: p.total,
            }
        });
        Ok(false)
    }

    /// Poll `/api/ps` until Ollama stops answering.
    async fn poll(&mut self) {
        let mut ticker = tokio::time::interval(self.config.timing.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if self.child.is_some() && !self.owns_ollama() {
                self.update(|s| s.managed = false);
            }
            let ps: PsResponse = match self.get_json(&OLLAMA.paths.ps).await {
                Ok(ps) => ps,
                Err(err) => {
                    let message = format!("Ollama stopped answering: {err:#}");
                    self.log.warn(&self.config.log_source, &message);
                    self.update(|s| {
                        s.state = ModelState::Failed("Ollama stopped answering".to_string());
                        s.loaded = false;
                        s.context_length = None;
                    });
                    return;
                }
            };
            let model = self.config.model.clone();
            let seen = ps.status_of(&model);
            let before = self.tx.borrow().clone();
            if seen.loaded && (!before.loaded || before.context_length != seen.context_length) {
                self.log.info(
                    &self.config.log_source,
                    format!(
                        "{model} loaded on {} with context {}",
                        seen.runner.as_deref().unwrap_or("an unknown runner"),
                        seen.context_length
                            .map_or_else(|| "unknown".to_string(), |c| c.to_string())
                    ),
                );
            } else if !seen.loaded && before.loaded {
                self.log
                    .info(&self.config.log_source, format!("{model} unloaded"));
            }
            let tag_runner = self.tag_runner.clone();
            self.update(|s| {
                s.loaded = seen.loaded;
                s.runner = seen.runner.or(tag_runner);
                s.context_length = seen.context_length;
            });
        }
    }
}

/// Spawn `<binary> serve` in its own session so it outlives EVY (and a Ctrl-C to EVY's terminal).
fn spawn_serve(config: &OllamaConfig, binary: &Path) -> Result<Child> {
    if let Some(dir) = config.log_path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&config.log_path)
        .with_context(|| format!("opening {}", config.log_path.display()))?;
    let host_port = config
        .origin
        .host_port()
        .context("only a local Ollama is started by EVY")?;
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(&config.serve_args)
        .env(&config.context_variable, config.context_length.to_string())
        .env(&config.host_variable, host_port)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .kill_on_drop(false);
    // SAFETY: `setsid` is async-signal-safe and touches no memory of the parent.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
        .with_context(|| format!("spawning {} serve", binary.display()))
}

/// `qwen3.5` and `qwen3.5:latest` name the same model; tags compare exactly otherwise.
fn same_model(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let last = s.rsplit('/').next().unwrap_or(s);
        if last.contains(':') {
            s.to_string()
        } else {
            format!("{s}:{}", OLLAMA.implicit_tag)
        }
    }
    norm(a) == norm(b)
}

#[derive(Deserialize)]
struct VersionResponse {
    version: String,
}

#[derive(Deserialize, Default)]
struct TagsResponse {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    details: Option<TagDetails>,
}

#[derive(Deserialize)]
struct TagDetails {
    #[serde(default)]
    runner: Option<String>,
}

impl TagsResponse {
    fn find(&self, model: &str) -> Option<&TagModel> {
        self.models
            .iter()
            .find(|m| same_model(&m.name, model) || same_model(&m.model, model))
    }
}

#[derive(Deserialize, Default)]
struct PsResponse {
    #[serde(default)]
    models: Vec<PsModel>,
}

#[derive(Deserialize)]
struct PsModel {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    runner: Option<String>,
}

/// What `/api/ps` says about one model.
#[derive(Debug, PartialEq, Eq, Default)]
struct PsStatus {
    loaded: bool,
    runner: Option<String>,
    context_length: Option<u64>,
}

impl PsResponse {
    fn status_of(&self, model: &str) -> PsStatus {
        self.models
            .iter()
            .find(|m| same_model(&m.name, model) || same_model(&m.model, model))
            .map(|m| PsStatus {
                loaded: true,
                runner: m.runner.clone(),
                context_length: m.context_length,
            })
            .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct PullProgress {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    completed: Option<u64>,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

/// A manager that touches nothing and reports `Ready` with the packaged model (engine tests).
pub struct NoopModelManager {
    tx: watch::Sender<ModelStatus>,
}

impl NoopModelManager {
    pub fn new() -> Self {
        NoopModelManager::for_settings(&Settings::defaults())
    }

    /// Ready with the model and origin of `settings`.
    pub fn for_settings(settings: &Settings) -> Self {
        let model = settings.model();
        let status = ModelStatus {
            state: ModelState::Ready,
            loaded: true,
            ..ModelStatus::new(model.ollama().base(), model.id().to_owned())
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
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use serde_json::{Value, json};

    use std::collections::BTreeMap;
    use std::sync::LazyLock;
    use std::time::Duration;

    use super::*;
    use crate::config::Environment;
    use crate::config::endpoints::parse_ollama_origin;
    use crate::config::operational::millis;
    use crate::contracts::fill;

    /// `config/fixtures/host/model.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        #[serde(rename = "client_timeout_ms", deserialize_with = "millis")]
        client_timeout: Duration,
        data_dir: PathBuf,
        log_path: PathBuf,
        binary_lookup: BinaryLookup,
        real: Real,
        names: Names,
        fake_ollama: FakeOllama,
        timing: Timing,
        pulls: Pulls,
        slow_start: SlowStart,
        serve: Serve,
        live: Live,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BinaryLookup {
        environment: BTreeMap<String, String>,
        expected: Vec<PathBuf>,
    }

    /// Expectations about the recorded `real_ps.json` and `real_tags.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Real {
        runner: String,
        context_length: u64,
        other_model: String,
        absent_model: String,
        empty_ps: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Names {
        same: Vec<(String, String)>,
        different: Vec<(String, String)>,
        host_ports: Vec<HostPort>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostPort {
        url: String,
        host_port: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FakeOllama {
        bind: String,
        /// `{addr}` is the listener's assigned address.
        endpoint: String,
        external_endpoint: String,
        version: String,
        runner: String,
        format: String,
        quantization_level: String,
        size: u64,
        #[serde(rename = "pull_line_interval_ms", deserialize_with = "millis")]
        pull_line_interval: Duration,
        pull_content_type: String,
        pull_request_stream: bool,
        loaded_context: u64,
        reloaded_context: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Timing {
        #[serde(rename = "poll_interval_ms", deserialize_with = "millis")]
        poll_interval: Duration,
        #[serde(rename = "start_timeout_ms", deserialize_with = "millis")]
        start_timeout: Duration,
        #[serde(rename = "pull_idle_timeout_ms", deserialize_with = "millis")]
        pull_idle_timeout: Duration,
        #[serde(rename = "short_start_timeout_ms", deserialize_with = "millis")]
        short_start_timeout: Duration,
        /// How long a test waits for a status.
        #[serde(rename = "wait_ms", deserialize_with = "millis")]
        wait: Duration,
        #[serde(rename = "retry_poll_ms", deserialize_with = "millis")]
        retry_poll: Duration,
        #[serde(rename = "stall_bound_ms", deserialize_with = "millis")]
        stall_bound: Duration,
        #[serde(rename = "marker_wait_ms", deserialize_with = "millis")]
        marker_wait: Duration,
        #[serde(rename = "never_started_ms", deserialize_with = "millis")]
        never_started: Duration,
        #[serde(rename = "winner_delay_ms", deserialize_with = "millis")]
        winner_delay: Duration,
        #[serde(rename = "polling_ms", deserialize_with = "millis")]
        polling: Duration,
        #[serde(rename = "stopped_ms", deserialize_with = "millis")]
        stopped: Duration,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Pulls {
        progress: ProgressPull,
        failed: FailedPull,
        stalled: StalledPull,
        error: RetriedPull,
        other_model: OtherModelPull,
        external: Lines,
        steady: SteadyPull,
    }

    /// Progress lines arriving more often than the idle timeout, for longer than it in total.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SteadyPull {
        lines: Vec<Value>,
        #[serde(rename = "line_interval_ms", deserialize_with = "millis")]
        line_interval: Duration,
        #[serde(rename = "idle_timeout_ms", deserialize_with = "millis")]
        idle_timeout: Duration,
    }

    /// A spawned `ollama serve` that answers some polls after it started.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SlowStart {
        #[serde(rename = "start_poll_ms", deserialize_with = "millis")]
        start_poll: Duration,
        #[serde(rename = "start_timeout_ms", deserialize_with = "millis")]
        start_timeout: Duration,
        /// How long after the serve started Ollama begins answering.
        #[serde(rename = "answer_after_ms", deserialize_with = "millis")]
        answer_after: Duration,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Lines {
        lines: Vec<Value>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProgressPull {
        lines: Vec<Value>,
        progress: Progress,
        first: String,
        logged: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Progress {
        status: String,
        completed: u64,
        total: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FailedPull {
        lines: Vec<Value>,
        attempts: usize,
        shown_at_least: usize,
        first: String,
        logged_once: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StalledPull {
        lines: Vec<Value>,
        stall_after: Vec<usize>,
        attempts: usize,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RetriedPull {
        lines: Vec<Value>,
        attempts: usize,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OtherModelPull {
        model: String,
        context_length: u64,
        runner: String,
        lines: Vec<Value>,
    }

    /// The fake `ollama` executable and its scripted endings.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Serve {
        binary: String,
        missing: [String; 3],
        spawned: String,
        spawned_tmp: String,
        /// Octal permission bits.
        mode: String,
        /// Lines of the script; `{tmp}`, `{spawned}`, `{tail}` and the variable names are filled.
        script: Vec<String>,
        log_line: String,
        args: String,
        up: String,
        ran: String,
        tails: Tails,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Tails {
        long: String,
        short: String,
        /// `{ran}` and `{up}` are marker files.
        first_only: String,
        bind_failure: String,
        dies: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Live {
        stop: Vec<String>,
        kill: String,
        log_dir: String,
        #[serde(rename = "gone_poll_ms", deserialize_with = "millis")]
        gone_poll: Duration,
        #[serde(rename = "gone_timeout_ms", deserialize_with = "millis")]
        gone_timeout: Duration,
        #[serde(rename = "ready_timeout_ms", deserialize_with = "millis")]
        ready_timeout: Duration,
        #[serde(rename = "loaded_timeout_ms", deserialize_with = "millis")]
        loaded_timeout: Duration,
        chat_path: String,
        chat: Value,
        runner: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/model.json")).unwrap()
    });

    fn defaults() -> Settings {
        Settings::defaults()
    }

    /// The packaged model (what the fake Ollama serves unless a test says otherwise).
    fn model_name() -> String {
        defaults().model().id().to_owned()
    }

    fn origin(url: &str) -> OllamaOrigin {
        parse_ollama_origin("test origin", url).unwrap()
    }

    /// `/api/ps` exactly as Ollama 0.40.21 printed it with the model loaded on MLX.
    const REAL_PS: &str = include_str!("../../../config/fixtures/host/real_ps.json");

    /// `/api/tags` exactly as Ollama 0.40.21 printed it.
    const REAL_TAGS: &str = include_str!("../../../config/fixtures/host/real_tags.json");

    /// The dependency graph has two rustls crypto providers (iroh: ring, reqwest: aws-lc-rs);
    /// reqwest must still build a client without a process-wide default being installed.
    #[test]
    fn reqwest_client_builds() {
        reqwest::Client::builder()
            .timeout(FX.client_timeout)
            .build()
            .unwrap();
        http_client(&OllamaConfig::for_host(
            &defaults(),
            &DataLayout::new(&FX.data_dir),
        ));
    }

    #[tokio::test]
    async fn noop_manager_reports_ready() {
        let m = NoopModelManager::new();
        m.start(LogSink::discard());
        let s = m.status().borrow().clone();
        assert_eq!(s.state, ModelState::Ready);
        assert_eq!(s.model, model_name());
        m.shutdown().await;
    }

    #[test]
    fn host_config_follows_the_settings() {
        let settings = defaults();
        let c = OllamaConfig::for_host(&settings, &DataLayout::new(&FX.data_dir));
        assert_eq!(&c.origin, settings.model().ollama());
        assert_eq!(c.context_length, settings.model().ollama_context());
        assert_eq!(c.log_path, FX.log_path);
        assert_eq!(c.binary_candidates, settings.model().binary_candidates());
    }

    /// `EVY_OLLAMA` comes first, then `PATH`, then the packaged locations.
    #[test]
    fn binary_candidates_follow_the_environment() {
        let lookup = &FX.binary_lookup;
        let env = Environment::from_pairs(
            lookup
                .environment
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str())),
        );
        let settings = Settings::resolve(&env).unwrap();
        // Override, then PATH, then Homebrew before /usr/local.
        assert_eq!(
            settings.model().binary_candidates(),
            lookup.expected.as_slice()
        );
    }

    #[test]
    fn parses_real_ps_output() {
        let ps: PsResponse = serde_json::from_str(REAL_PS).unwrap();
        assert_eq!(
            ps.status_of(&model_name()),
            PsStatus {
                loaded: true,
                runner: Some(FX.real.runner.clone()),
                context_length: Some(FX.real.context_length),
            }
        );
        // Another model loaded, or nothing loaded: ours is not.
        assert_eq!(ps.status_of(&FX.real.other_model), PsStatus::default());
        let empty: PsResponse = serde_json::from_value(FX.real.empty_ps.clone()).unwrap();
        assert_eq!(empty.status_of(&model_name()), PsStatus::default());
    }

    #[test]
    fn parses_real_tags_output() {
        let tags: TagsResponse = serde_json::from_str(REAL_TAGS).unwrap();
        let m = tags.find(&model_name()).unwrap();
        assert_eq!(
            m.details.as_ref().unwrap().runner.as_deref(),
            Some(FX.real.runner.as_str())
        );
        assert!(tags.find(&FX.real.absent_model).is_none());
    }

    #[test]
    fn model_names_and_endpoints() {
        for (a, b) in &FX.names.same {
            assert!(same_model(a, b), "{a} = {b}");
        }
        for (a, b) in &FX.names.different {
            assert!(!same_model(a, b), "{a} != {b}");
        }
        for case in &FX.names.host_ports {
            assert_eq!(
                origin(&case.url).host_port(),
                case.host_port,
                "{}",
                case.url
            );
        }
    }

    #[test]
    fn binary_lookup_takes_the_first_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join(&FX.serve.binary);
        std::fs::write(&real, "").unwrap();
        let missing = tmp.path().join(&FX.serve.missing[0]);
        assert_eq!(
            locate_binary(&[missing.clone(), real.clone()]),
            Some(real.clone())
        );
        assert_eq!(locate_binary(&[missing]), None);
        // A directory named `ollama` is not a binary.
        assert_eq!(locate_binary(&[tmp.path().to_path_buf()]), None);
    }

    // ---------------------------------------------------------------- fake Ollama

    #[derive(Default)]
    struct Fake {
        /// Answer at all (every endpoint returns 503 otherwise).
        up: AtomicBool,
        /// Also answer once this file exists (set by a fake `ollama serve` script).
        up_marker: Option<PathBuf>,
        tags: Mutex<Vec<String>>,
        ps: Mutex<Value>,
        /// NDJSON lines `/api/pull` streams, one per `pull_line_interval`.
        pull_lines: Vec<Value>,
        /// Overrides the fixture's `pull_line_interval`.
        pull_line_interval: Option<Duration>,
        /// `/api/pull` goes silent after this many lines (0: before sending the headers).
        pull_stall_after: Option<usize>,
        pull_bodies: Mutex<Vec<Value>>,
        ps_calls: AtomicUsize,
        /// When each `/api/version` request arrived, answered or not.
        version_calls: Mutex<Vec<Instant>>,
    }

    impl Fake {
        fn is_up(&self) -> bool {
            self.up.load(Ordering::SeqCst) || self.up_marker.as_ref().is_some_and(|p| p.exists())
        }
    }

    fn loaded_ps(ctx: u64) -> Value {
        let model = model_name();
        let f = &FX.fake_ollama;
        json!({"models":[{"name":model,"model":model,"size":f.size,"context_length":ctx,"runner":f.runner,
                          "details":{"format":f.format,"quantization_level":f.quantization_level}}]})
    }

    fn no_models() -> Value {
        FX.real.empty_ps.clone()
    }

    fn unavailable() -> Response {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    }

    async fn version(State(f): State<Arc<Fake>>) -> Response {
        f.version_calls.lock().unwrap().push(Instant::now());
        if !f.is_up() {
            return unavailable();
        }
        axum::Json(json!({"version": FX.fake_ollama.version})).into_response()
    }

    async fn tags(State(f): State<Arc<Fake>>) -> Response {
        if !f.is_up() {
            return unavailable();
        }
        let models: Vec<Value> = f
            .tags
            .lock()
            .unwrap()
            .iter()
            .map(|n| {
                let o = &FX.fake_ollama;
                json!({"name":n,"model":n,"size":o.size,"details":{"format":o.format,"runner":o.runner}})
            })
            .collect();
        axum::Json(json!({ "models": models })).into_response()
    }

    async fn ps(State(f): State<Arc<Fake>>) -> Response {
        if !f.is_up() {
            return unavailable();
        }
        f.ps_calls.fetch_add(1, Ordering::SeqCst);
        axum::Json(f.ps.lock().unwrap().clone()).into_response()
    }

    async fn pull(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
        if !f.is_up() {
            return unavailable();
        }
        f.pull_bodies.lock().unwrap().push(body.clone());
        let succeeds = f
            .pull_lines
            .iter()
            .any(|l| l["status"] == OLLAMA.pull_success.as_str());
        if succeeds {
            f.tags
                .lock()
                .unwrap()
                .push(body["model"].as_str().unwrap().to_string());
        }
        if f.pull_stall_after == Some(0) {
            std::future::pending::<()>().await;
        }
        let lines = f.pull_lines.clone();
        let interval = f
            .pull_line_interval
            .unwrap_or(FX.fake_ollama.pull_line_interval);
        let stream = futures::stream::iter(lines).then(move |line| async move {
            tokio::time::sleep(interval).await;
            Ok::<_, Infallible>(format!("{line}\n"))
        });
        let stream = match f.pull_stall_after {
            Some(n) => stream.take(n).chain(futures::stream::pending()).boxed(),
            None => stream.boxed(),
        };
        Response::builder()
            .header("content-type", FX.fake_ollama.pull_content_type.as_str())
            .body(Body::from_stream(stream))
            .unwrap()
    }

    /// Serve `fake` on a loopback port; returns the endpoint URL.
    async fn serve(fake: Arc<Fake>) -> String {
        let paths = &OLLAMA.paths;
        let app = Router::new()
            .route(&paths.version, get(version))
            .route(&paths.tags, get(tags))
            .route(&paths.ps, get(ps))
            .route(&paths.pull, post(pull))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind(&FX.fake_ollama.bind)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        endpoint_at(&FX.fake_ollama.endpoint, addr)
    }

    fn endpoint_at(template: &str, addr: std::net::SocketAddr) -> String {
        fill(template, &[("addr", &addr.to_string())])
    }

    /// The address of a loopback port nothing listens on.
    fn dead_addr() -> std::net::SocketAddr {
        let l = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
        l.local_addr().unwrap()
    }

    /// A loopback endpoint nothing listens on.
    fn dead_endpoint() -> String {
        endpoint_at(&FX.fake_ollama.endpoint, dead_addr())
    }

    /// The pull request body Ollama expects for `model`.
    fn pull_body(model: &str) -> Value {
        json!({"model": model, "stream": FX.fake_ollama.pull_request_stream})
    }

    fn test_config(endpoint: String, dir: &Path) -> OllamaConfig {
        let settings = defaults();
        let base = OllamaConfig::for_host(&settings, &DataLayout::new(dir));
        let t = &FX.timing;
        OllamaConfig {
            origin: origin(&endpoint),
            binary_candidates: Vec::new(),
            timing: ModelTiming {
                poll_interval: t.poll_interval,
                start_timeout: t.start_timeout,
                pull_idle_timeout: t.pull_idle_timeout,
                ..base.timing
            },
            ..base
        }
    }

    /// A config built from settings whose operational inputs `adjust` changed.
    fn scaled_config(
        endpoint: String,
        dir: &Path,
        adjust: impl FnOnce(&mut crate::config::operational::Operational),
    ) -> OllamaConfig {
        let settings = defaults().with_operational(adjust).unwrap();
        OllamaConfig {
            origin: origin(&endpoint),
            binary_candidates: Vec::new(),
            ..OllamaConfig::for_host(&settings, &DataLayout::new(dir))
        }
    }

    async fn wait_for(
        m: &OllamaManager,
        what: &str,
        pred: impl FnMut(&ModelStatus) -> bool,
    ) -> ModelStatus {
        let mut rx = m.status();
        match tokio::time::timeout(FX.timing.wait, rx.wait_for(pred)).await {
            Ok(Ok(s)) => s.clone(),
            _ => panic!(
                "timed out waiting for {what}; last: {:?}",
                m.status().borrow()
            ),
        }
    }

    /// Record every distinct state the manager publishes.
    fn record_states(m: &OllamaManager) -> Arc<Mutex<Vec<ModelState>>> {
        let seen = Arc::new(Mutex::new(vec![m.status().borrow().state.clone()]));
        let mut rx = m.status();
        let out = seen.clone();
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let state = rx.borrow_and_update().state.clone();
                let mut v = out.lock().unwrap();
                if v.last() != Some(&state) {
                    v.push(state);
                }
            }
        });
        seen
    }

    fn fake_with_model() -> Fake {
        let f = Fake::default();
        f.up.store(true, Ordering::SeqCst);
        *f.tags.lock().unwrap() = vec![model_name()];
        *f.ps.lock().unwrap() = no_models();
        f
    }

    /// Waits until `/api/pull` was called `attempts` times.
    async fn pull_attempts(fake: &Fake, attempts: usize) {
        tokio::time::timeout(FX.timing.wait, async {
            while fake.pull_bodies.lock().unwrap().len() < attempts {
                tokio::time::sleep(FX.timing.retry_poll).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{attempts} pull attempts"));
    }

    #[tokio::test]
    async fn detects_a_running_ollama_and_polls_ps() {
        let fake = Arc::new(fake_with_model());
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let m = OllamaManager::new(test_config(endpoint.clone(), tmp.path()));
        m.start(LogSink::discard());

        let f = &FX.fake_ollama;
        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert_eq!(s.version.as_deref(), Some(f.version.as_str()));
        assert!(!s.managed, "this host did not start Ollama");
        assert_eq!(s.endpoint, endpoint);
        assert_eq!(s.model, model_name());
        assert_eq!(
            s.runner.as_deref(),
            Some(f.runner.as_str()),
            "runner from /api/tags"
        );
        assert!(fake.pull_bodies.lock().unwrap().is_empty(), "no pull");

        // The model gets loaded: the next poll shows it.
        *fake.ps.lock().unwrap() = loaded_ps(f.loaded_context);
        let s = wait_for(&m, "loaded", |s| s.loaded).await;
        assert_eq!(s.runner.as_deref(), Some(f.runner.as_str()));
        assert_eq!(s.context_length, Some(f.loaded_context));
        assert_eq!(s.state, ModelState::Ready);

        // And unloaded again.
        *fake.ps.lock().unwrap() = no_models();
        let s = wait_for(&m, "unloaded", |s| !s.loaded).await;
        assert_eq!(s.context_length, None);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn missing_model_is_pulled_with_progress() {
        let scenario = &FX.pulls.progress;
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            ..fake_with_model()
        };
        fake.tags.lock().unwrap().clear();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let m = OllamaManager::new(test_config(endpoint, tmp.path()));
        let states = record_states(&m);
        let (log, mut log_rx) = LogSink::channel();
        m.start(log);

        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert_eq!(s.runner.as_deref(), Some(FX.fake_ollama.runner.as_str()));
        let bodies = fake.pull_bodies.lock().unwrap().clone();
        assert_eq!(bodies, vec![pull_body(&model_name())]);

        let states = states.lock().unwrap().clone();
        let progress = &scenario.progress;
        assert!(
            states.contains(&ModelState::Pulling {
                status: progress.status.clone(),
                completed: Some(progress.completed),
                total: Some(progress.total),
            }),
            "{states:?}"
        );
        assert!(states.contains(&ModelState::Pulling {
            status: scenario.first.clone(),
            completed: None,
            total: None,
        }));
        assert_eq!(states.last(), Some(&ModelState::Ready));

        let mut lines = Vec::new();
        while let Ok(l) = log_rx.try_recv() {
            lines.push(l.message);
        }
        assert!(lines.contains(&scenario.logged), "{lines:?}");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_pull_is_reported() {
        let scenario = &FX.pulls.failed;
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            ..fake_with_model()
        };
        fake.tags.lock().unwrap().clear();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let m = OllamaManager::new(test_config(endpoint, tmp.path()));
        let states = record_states(&m);
        let (log, mut log_rx) = LogSink::channel();
        m.start(log);
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        let ModelState::Failed(msg) = s.state else {
            unreachable!()
        };
        assert!(msg.contains("file does not exist"), "{msg}");

        // It keeps retrying (and showing progress), but logs the outage once.
        pull_attempts(&fake, scenario.attempts).await;
        m.shutdown().await;
        let pulling = ModelState::Pulling {
            status: scenario.first.clone(),
            completed: None,
            total: None,
        };
        let shown = states
            .lock()
            .unwrap()
            .iter()
            .filter(|s| **s == pulling)
            .count();
        assert!(
            shown >= scenario.shown_at_least,
            "progress shown on every attempt: {shown}"
        );
        let mut lines = Vec::new();
        while let Ok(l) = log_rx.try_recv() {
            lines.push(l.message);
        }
        let count = |needle: &str| lines.iter().filter(|l| l.contains(needle)).count();
        for needle in &scenario.logged_once {
            assert_eq!(count(needle), 1, "{needle}: {lines:#?}");
        }
    }

    /// Ollama accepts the pull, then sends nothing: before the headers, or after one line.
    #[tokio::test]
    async fn a_stalled_pull_fails_after_the_idle_timeout_and_is_retried() {
        let scenario = &FX.pulls.stalled;
        for &stall_after in &scenario.stall_after {
            let fake = Fake {
                pull_lines: scenario.lines.clone(),
                pull_stall_after: Some(stall_after),
                ..fake_with_model()
            };
            fake.tags.lock().unwrap().clear();
            let fake = Arc::new(fake);
            let endpoint = serve(fake.clone()).await;
            let tmp = tempfile::tempdir().unwrap();
            let config = test_config(endpoint, tmp.path());
            let idle = FX.timing.pull_idle_timeout;
            assert_eq!(config.timing.pull_idle_timeout, idle);
            let m = OllamaManager::new(config);
            let started = Instant::now();
            m.start(LogSink::discard());
            let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
            let ModelState::Failed(msg) = s.state else {
                unreachable!()
            };
            assert_eq!(
                msg,
                format!(
                    "Could not download {}: no progress for {} s",
                    model_name(),
                    idle.as_secs()
                ),
                "stall after {stall_after} lines"
            );
            assert!(started.elapsed() < FX.timing.stall_bound);
            pull_attempts(&fake, scenario.attempts).await;
            m.shutdown().await;
        }
    }

    /// The idle timeout counts read inactivity, not the pull's total time: a pull that keeps
    /// sending progress succeeds although it takes longer than the timeout.
    #[tokio::test]
    async fn a_pull_that_keeps_sending_progress_outlasts_the_idle_timeout() {
        let scenario = &FX.pulls.steady;
        let lines = u32::try_from(scenario.lines.len()).unwrap();
        assert!(scenario.line_interval < scenario.idle_timeout);
        assert!(scenario.line_interval * lines > scenario.idle_timeout);
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            pull_line_interval: Some(scenario.line_interval),
            ..fake_with_model()
        };
        fake.tags.lock().unwrap().clear();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let config = scaled_config(endpoint, tmp.path(), |o| {
            o.timing.long_operation_timeout = scenario.idle_timeout;
        });
        assert_eq!(config.timing.pull_idle_timeout, scenario.idle_timeout);
        let m = OllamaManager::new(config);
        let states = record_states(&m);
        let started = Instant::now();
        m.start(LogSink::discard());

        wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert!(started.elapsed() > scenario.idle_timeout);
        assert_eq!(
            fake.pull_bodies.lock().unwrap().len(),
            1,
            "one pull, no retry"
        );
        let states = states.lock().unwrap().clone();
        assert!(
            !states.iter().any(|s| matches!(s, ModelState::Failed(_))),
            "{states:?}"
        );
        m.shutdown().await;
    }

    #[tokio::test]
    async fn unreachable_and_no_binary_is_not_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = test_config(dead_endpoint(), tmp.path());
        config.binary_candidates = vec![tmp.path().join(&FX.serve.missing[1])];
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        assert_eq!(
            s.state,
            ModelState::Failed(defaults().model().not_installed().into())
        );
        assert!(!s.managed);
        m.shutdown().await;
    }

    /// A configured model other than the packaged one, on a non-default port, is what every
    /// version, tags, pull and running-model request names.
    #[tokio::test]
    async fn a_configured_model_is_checked_pulled_and_polled_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let scenario = &FX.pulls.other_model;
        let other = scenario.model.as_str();
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            ..Fake::default()
        };
        fake.up.store(true, Ordering::SeqCst);
        *fake.ps.lock().unwrap() = json!({"models": [
            {"name": other, "model": other, "context_length": scenario.context_length, "runner": scenario.runner}
        ]});
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let mut config = test_config(endpoint.clone(), tmp.path());
        config.model = other.to_owned();
        let m = OllamaManager::new(config);
        assert_eq!(m.status().borrow().model, other);
        assert_eq!(m.status().borrow().endpoint, endpoint);
        m.start(LogSink::discard());
        let s = wait_for(&m, "loaded", |s| s.loaded).await;
        assert_eq!(s.state, ModelState::Ready);
        assert_eq!(s.context_length, Some(scenario.context_length));
        assert_eq!(*fake.pull_bodies.lock().unwrap(), vec![pull_body(other)]);
        assert_eq!(*fake.tags.lock().unwrap(), vec![other.to_owned()]);
        m.shutdown().await;
    }

    /// An externally managed origin that does not answer is reported; EVY never spawns a serve
    /// for it, even with a binary at hand.
    #[tokio::test]
    async fn an_unreachable_external_origin_is_never_started() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
        let dead = endpoint_at(&FX.fake_ollama.external_endpoint, dead_addr());
        let mut config = test_config(dead, tmp.path());
        assert_eq!(config.origin.management(), OllamaManagement::External);
        config.binary_candidates = vec![bin];
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        let ModelState::Failed(message) = s.state else {
            unreachable!()
        };
        assert!(message.contains("unavailable"), "{message}");
        assert!(!s.managed);
        tokio::time::sleep(FX.timing.never_started).await;
        assert!(
            !tmp.path().join(&FX.serve.spawned).exists(),
            "spawned a serve"
        );
        m.shutdown().await;
    }

    /// An externally managed origin missing the model is reported, never pulled into.
    #[tokio::test]
    async fn an_external_origin_without_the_model_is_never_pulled_into() {
        let fake = Fake {
            pull_lines: FX.pulls.external.lines.clone(),
            ..Fake::default()
        };
        fake.up.store(true, Ordering::SeqCst);
        *fake.ps.lock().unwrap() = no_models();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let mut config = test_config(endpoint, tmp.path());
        // The same listener, treated as a service EVY does not manage.
        config.origin = OllamaOrigin::external_for_tests(config.origin.url().clone());
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        let ModelState::Failed(message) = s.state else {
            unreachable!()
        };
        assert!(message.contains("not available"), "{message}");
        assert!(fake.pull_bodies.lock().unwrap().is_empty());
        m.shutdown().await;
    }

    /// Write an executable fake `ollama` that records how it was started into `<dir>/spawned`.
    fn fake_binary(dir: &Path, tail: &str) -> PathBuf {
        let serve = &FX.serve;
        let path = dir.join(&serve.binary);
        let model = defaults();
        let script = fill(
            &serve.script.join("\n"),
            &[
                ("tmp", &dir.join(&serve.spawned_tmp).display().to_string()),
                ("spawned", &dir.join(&serve.spawned).display().to_string()),
                ("context_variable", model.model().context_variable()),
                ("host_variable", model.model().host_variable()),
                ("tail", tail),
            ],
        );
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        let mode = u32::from_str_radix(&serve.mode, 8).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[tokio::test]
    async fn spawns_a_detached_serve_with_the_context_length() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
        let fake = Fake {
            up_marker: Some(tmp.path().join(&FX.serve.spawned)),
            ..fake_with_model()
        };
        fake.up.store(false, Ordering::SeqCst);
        let endpoint = serve(Arc::new(fake)).await;
        let mut config = test_config(endpoint.clone(), tmp.path());
        config.binary_candidates = vec![tmp.path().join(&FX.serve.missing[2]), bin];
        let m = OllamaManager::new(config);
        let states = record_states(&m);
        m.start(LogSink::discard());

        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert!(s.managed, "this host started Ollama");
        assert!(states.lock().unwrap().contains(&ModelState::Starting));

        let spawned = std::fs::read_to_string(tmp.path().join(&FX.serve.spawned)).unwrap();
        let field = |k: &str| {
            spawned
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{k}=")))
                .unwrap()
                .to_string()
        };
        assert_eq!(field("args"), FX.serve.args);
        assert_eq!(
            field("ctx"),
            defaults().model().ollama_context().to_string()
        );
        assert_eq!(Some(field("host")), origin(&endpoint).host_port());
        assert_eq!(field("pid"), field("pgid"), "own session and process group");
        let log = std::fs::read_to_string(DataLayout::new(tmp.path()).ollama_log()).unwrap();
        assert!(log.contains(&FX.serve.log_line), "{log}");
        m.shutdown().await;
    }

    /// The serve this host started stays `managed` while pulls fail and are retried, until it
    /// exits.
    #[tokio::test]
    async fn a_started_serve_stays_managed_across_failed_pulls_until_it_exits() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_binary(tmp.path(), &FX.serve.tails.short);
        let fake = Fake {
            up_marker: Some(tmp.path().join(&FX.serve.spawned)),
            pull_lines: FX.pulls.error.lines.clone(),
            ..fake_with_model()
        };
        fake.up.store(false, Ordering::SeqCst);
        fake.tags.lock().unwrap().clear();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let mut config = test_config(endpoint, tmp.path());
        config.binary_candidates = vec![bin];
        let m = OllamaManager::new(config);
        let (log, mut log_rx) = LogSink::channel();
        m.start(log);

        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        assert!(s.managed);
        // The retry finds Ollama answering: still the serve this host started.
        pull_attempts(&fake, FX.pulls.error.attempts).await;
        assert!(m.status().borrow().managed, "{:?}", m.status().borrow());

        // Once it exits, whoever answers next is not ours.
        let s = wait_for(&m, "not managed", |s| !s.managed).await;
        assert_eq!(s.version.as_deref(), Some(FX.fake_ollama.version.as_str()));
        m.shutdown().await;
        let mut lines = Vec::new();
        while let Ok(l) = log_rx.try_recv() {
            lines.push(l.message);
        }
        assert!(
            lines
                .iter()
                .any(|l| l.contains("the ollama serve this host started exited")),
            "{lines:#?}"
        );
    }

    /// The serve this host started exits while pulls fail, Ollama stops answering, and the
    /// replacement serve never answers: `managed` clears although every retry fails to start.
    #[tokio::test]
    async fn a_started_serve_that_exits_is_unmanaged_while_its_replacement_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let up = tmp.path().join(&FX.serve.up);
        let ran = tmp.path().join(&FX.serve.ran);
        // The first serve answers for a while, then exits; every later serve exits at once.
        let bin = fake_binary(
            tmp.path(),
            &fill(
                &FX.serve.tails.first_only,
                &[
                    ("ran", &ran.display().to_string()),
                    ("up", &up.display().to_string()),
                ],
            ),
        );
        let fake = Fake {
            up_marker: Some(up),
            pull_lines: FX.pulls.error.lines.clone(),
            ..Fake::default()
        };
        let endpoint = serve(Arc::new(fake)).await;
        let mut config = test_config(endpoint, tmp.path());
        config.binary_candidates = vec![bin];
        config.timing.start_timeout = FX.timing.short_start_timeout;
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());

        let s = wait_for(&m, "Failed pull", |s| {
            matches!(s.state, ModelState::Failed(_))
        })
        .await;
        assert!(s.managed);
        wait_for(&m, "not managed", |s| !s.managed).await;
        let s = wait_for(&m, "the replacement failed", |s| {
            matches!(&s.state, ModelState::Failed(msg) if msg.starts_with("Ollama did not start"))
        })
        .await;
        assert!(!s.managed, "{s:?}");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn losing_the_start_race_finds_the_winner() {
        let tmp = tempfile::tempdir().unwrap();
        // Our `serve` dies at once (bind failure); the winner answers a little later.
        let bin = fake_binary(tmp.path(), &FX.serve.tails.bind_failure);
        let fake = Arc::new(fake_with_model());
        fake.up.store(false, Ordering::SeqCst);
        let endpoint = serve(fake.clone()).await;
        let mut config = test_config(endpoint, tmp.path());
        config.binary_candidates = vec![bin];
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());

        wait_for(&m, "Starting", |s| s.state == ModelState::Starting).await;
        let marker = tmp.path().join(&FX.serve.spawned);
        tokio::time::timeout(FX.timing.marker_wait, async {
            while !marker.exists() {
                tokio::time::sleep(FX.timing.retry_poll).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(FX.timing.winner_delay).await;
        assert_eq!(m.status().borrow().state, ModelState::Starting);
        fake.up.store(true, Ordering::SeqCst);

        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert!(!s.managed, "the other host's serve is the one running");
        m.shutdown().await;
    }

    /// A spawned serve that answers only after several polls is still found before the start
    /// timeout, and the version checks are at least the start poll apart.
    #[tokio::test]
    async fn a_serve_that_answers_late_is_found_by_polls_a_start_poll_apart() {
        let slow = &FX.slow_start;
        assert!(slow.start_poll < slow.answer_after && slow.answer_after < slow.start_timeout);
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
        let fake = Arc::new(fake_with_model());
        fake.up.store(false, Ordering::SeqCst);
        let endpoint = serve(fake.clone()).await;
        let mut config = scaled_config(endpoint, tmp.path(), |o| {
            o.timing.poll = slow.start_poll;
            o.timing.command_timeout = slow.start_timeout;
        });
        assert_eq!(config.timing.start_poll, slow.start_poll);
        assert_eq!(config.timing.start_timeout, slow.start_timeout);
        config.binary_candidates = vec![bin];
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());

        let marker = tmp.path().join(&FX.serve.spawned);
        tokio::time::timeout(FX.timing.marker_wait, async {
            while !marker.exists() {
                tokio::time::sleep(FX.timing.retry_poll).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(slow.answer_after).await;
        fake.up.store(true, Ordering::SeqCst);

        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert!(s.managed, "found the serve this host started");
        m.shutdown().await;
        // The first check found nothing and started the serve; the rest are its start polls.
        let calls = fake.version_calls.lock().unwrap().clone();
        let polls = &calls[1..];
        assert!(polls.len() > 1, "unanswered polls were retried: {polls:?}");
        for pair in polls.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap >= slow.start_poll, "polls {gap:?} apart");
        }
    }

    #[tokio::test]
    async fn a_serve_that_never_answers_fails_after_the_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = fake_binary(tmp.path(), &FX.serve.tails.dies);
        let mut config = test_config(dead_endpoint(), tmp.path());
        config.binary_candidates = vec![bin];
        config.timing.start_timeout = FX.timing.short_start_timeout;
        let m = OllamaManager::new(config);
        m.start(LogSink::discard());
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        let ModelState::Failed(msg) = s.state else {
            unreachable!()
        };
        assert!(msg.starts_with("Ollama did not start"), "{msg}");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn ollama_going_away_leaves_ready_and_recovers() {
        let fake = Arc::new(fake_with_model());
        let context = FX.fake_ollama.reloaded_context;
        *fake.ps.lock().unwrap() = loaded_ps(context);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let m = OllamaManager::new(test_config(endpoint, tmp.path()));
        m.start(LogSink::discard());
        wait_for(&m, "loaded", |s| s.loaded && s.state == ModelState::Ready).await;

        fake.up.store(false, Ordering::SeqCst);
        let s = wait_for(&m, "not ready", |s| s.state != ModelState::Ready).await;
        assert!(!s.loaded);

        fake.up.store(true, Ordering::SeqCst);
        let s = wait_for(&m, "Ready again", |s| {
            s.state == ModelState::Ready && s.loaded
        })
        .await;
        assert_eq!(s.context_length, Some(context));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_stops_polling() {
        let fake = Arc::new(fake_with_model());
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let m = OllamaManager::new(test_config(endpoint, tmp.path()));
        m.start(LogSink::discard());
        wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        tokio::time::sleep(FX.timing.polling).await;
        m.shutdown().await;
        let calls = fake.ps_calls.load(Ordering::SeqCst);
        assert!(calls >= 1);
        tokio::time::sleep(FX.timing.stopped).await;
        assert_eq!(fake.ps_calls.load(Ordering::SeqCst), calls);
        m.shutdown().await; // idempotent
    }

    // ---------------------------------------------------------------- live

    /// Against the real Ollama install. Stops any running `ollama serve`, lets the manager spawn a
    /// detached one, and checks `/api/ps` after one chat request. Leaves that serve running.
    ///
    /// `cargo test -p evy-host --lib model::tests::live_ollama -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs the real Ollama install; stops and restarts `ollama serve`"]
    async fn live_ollama() {
        // Stop whatever serves the local origin now; it is restarted by the manager below.
        let live = &FX.live;
        let (stop, stop_args) = live.stop.split_first().unwrap();
        let pids = std::process::Command::new(stop)
            .args(stop_args)
            .output()
            .unwrap();
        for pid in String::from_utf8_lossy(&pids.stdout).split_whitespace() {
            println!("stopping ollama serve pid {pid}");
            let _ = std::process::Command::new(&live.kill).arg(pid).status();
        }
        let settings = Settings::resolve(&Environment::from_process()).unwrap();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(&live.log_dir);
        let config = OllamaConfig::for_host(&settings, &DataLayout::new(&log_dir));
        let http = http_client(&config);
        let endpoint = config.endpoint();
        let model = config.model.clone();
        let gone = async {
            while http
                .get(format!("{endpoint}{}", OLLAMA.paths.version))
                .send()
                .await
                .is_ok()
            {
                tokio::time::sleep(live.gone_poll).await;
            }
        };
        tokio::time::timeout(live.gone_timeout, gone)
            .await
            .expect("old ollama serve did not stop");

        let m = OllamaManager::new(config);
        let (log, mut log_rx) = LogSink::channel();
        m.start(log);
        let mut rx = m.status();
        let s = tokio::time::timeout(
            live.ready_timeout,
            rx.wait_for(|s| {
                s.state == ModelState::Ready || matches!(s.state, ModelState::Failed(_))
            }),
        )
        .await
        .expect("Ready in time")
        .unwrap()
        .clone();
        assert_eq!(s.state, ModelState::Ready, "{s:?}");
        assert!(s.managed, "this test started ollama serve");
        println!("ready: {s:?}");

        let mut chat = live.chat.clone();
        chat["model"] = json!(model);
        let reply: Value = http
            .post(format!("{endpoint}{}", live.chat_path))
            .json(&chat)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        println!("reply: {}", reply["choices"][0]["message"]["content"]);

        let s = tokio::time::timeout(live.loaded_timeout, rx.wait_for(|s| s.loaded))
            .await
            .expect("loaded in time")
            .unwrap()
            .clone();
        let ps: Value = http
            .get(format!("{endpoint}{}", OLLAMA.paths.ps))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        println!("/api/ps: {ps}");
        println!("status: {s:?}");
        while let Ok(l) = log_rx.try_recv() {
            println!("log: {l}");
        }
        assert_eq!(s.runner.as_deref(), Some(live.runner.as_str()));
        assert!(s.managed);
        m.shutdown().await;
        assert_eq!(
            s.context_length,
            Some(settings.model().ollama_context()),
            "OLLAMA_CONTEXT_LENGTH did not reach the MLX runner"
        );
    }
}
