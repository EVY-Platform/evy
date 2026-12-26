//! Local model manager: the shared Ollama service.
//!
//! Ollama is **one shared local service**: two hosts on one Mac share it, so EVY stops it only to
//! update it (`servers.rs`). A **local** Ollama (loopback, http) that is not running is started, and
//! installed first when it is nowhere on this computer (`install.rs`). A missing model is pulled into
//! it. Any other origin is **externally managed**: probed only. EVY never spawns, pulls into or
//! follows a redirect away from it; an unreachable service or a missing model is reported.
//!
//! The answers of `/api/version`, `/api/tags`, `/api/ps` and `/api/pull` are the structs below
//! (checked against Ollama 0.40.21).

pub mod check;
mod install;
mod servers;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use evy_contracts::OLLAMA;
use futures::StreamExt as _;
use serde::Deserialize;
use tokio::process::Child;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::api::{ModelState, ModelStatus, StartFailure};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::{Component, DataLayout, HostConfig, ModelTiming, Settings};
use crate::deps::InstallHolds;
use crate::deps::environment::HostEnvironment;
use crate::deps::installs::Installs;
use crate::deps::provider::Resolved;
use crate::deps::{self, Purpose};
use crate::disk::blocking;
use crate::log::LogSink;
use crate::process_group::new_session;
use crate::runtime::process::stop_group;
use crate::store::Store;
use install::{ServerTool, installing};

#[async_trait]
pub trait ModelManager: Send + Sync {
    /// Begin managing in the background (spawns tokio tasks, so call it inside a tokio runtime)
    /// and return immediately. Progress and state are published through [`ModelManager::status`].
    /// Called once, for the first runtime that accepts its settings.
    fn start(&self, log: LogSink);

    /// `failures` is told when the chat store fails from now on. Called before [`ModelManager::start`].
    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>);

    /// Current status; changes are published on every state transition and `/api/ps` poll.
    fn status(&self) -> watch::Receiver<ModelStatus>;

    /// The tools it does not install, whatever is missing.
    fn install_holds(&self) -> InstallHolds;

    /// Stop background polling. Never stops Ollama.
    async fn shutdown(&self);

    /// Stops managing the server while its program is updated, until [`ModelManager::resume`], and
    /// shows `step`. The server runs on.
    async fn pause(&self, step: String);

    /// Shows a step of the update.
    fn show_update(&self, step: String);

    /// Ends the servers that run from `program`: those EVY started, and the one a service of the
    /// owner keeps running.
    async fn end_servers(&self, program: &Path) -> Result<()>;

    /// Manages the server again after [`ModelManager::pause`]: looks whether it answers, and starts
    /// it when it does not. Changes nothing otherwise.
    fn resume(&self);
}

/// Settings for [`OllamaManager`]. Tests point `origin` at an in-test HTTP server.
#[derive(Clone, Debug)]
pub struct OllamaConfig {
    pub origin: OllamaOrigin,
    pub model: String,
    /// Sent to a spawned `ollama serve` (as [`OllamaConfig::context_variable`]).
    pub context_length: u64,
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
}

impl OllamaConfig {
    pub fn for_host(settings: &Settings, layout: &DataLayout) -> Self {
        let m = settings.model();
        OllamaConfig {
            origin: m.ollama().clone(),
            model: m.id().to_owned(),
            context_length: m.ollama_context(),
            log_path: layout.ollama_log(),
            timing: m.timing(),
            serve_args: m.serve_args().to_vec(),
            context_variable: m.context_variable().to_owned(),
            host_variable: m.host_variable().to_owned(),
            use_proxy: m.use_proxy(),
        }
    }

    pub fn endpoint(&self) -> String {
        self.origin.base()
    }

    /// [`Self::install_values`] of a server on this computer, which is the only one EVY installs.
    pub(crate) fn local_install_values(&self) -> Option<Vec<(String, String)>> {
        let local = self.origin.management() == OllamaManagement::Local;
        local.then(|| self.install_values())
    }

    /// What `config/install/ollama.json` may name.
    fn install_values(&self) -> Vec<(String, String)> {
        vec![
            ("server".to_owned(), self.endpoint()),
            ("version_path".to_owned(), OLLAMA.paths.version.to_owned()),
            ("context".to_owned(), self.context_length.to_string()),
            ("context_variable".to_owned(), self.context_variable.clone()),
            // Nothing is installed for a server elsewhere.
            (
                "host".to_owned(),
                self.origin.host_port().unwrap_or_default(),
            ),
            ("host_variable".to_owned(), self.host_variable.clone()),
        ]
    }
}

impl ServerTool {
    /// The model server `config/dependencies.json` names, on the computer `config` is for.
    fn for_host(
        config: &HostConfig,
        ollama: &OllamaConfig,
        owner: &HostEnvironment,
        store: Arc<Store>,
    ) -> Result<ServerTool> {
        let registry = deps::registry()?;
        let name = (registry.chosen(Purpose::ModelServer)).context("no model server is chosen")?;
        let provider =
            Arc::new(registry.system_tool(name, config, owner, ollama.install_values())?);
        let settings = config.settings.install();
        let holds = InstallHolds::default();
        Ok(ServerTool {
            name,
            installs: Installs::new((name, registry.label(name)?), provider, settings, &holds),
            holds,
            lock: registry.install_lock(config, owner)?,
            store,
            failures: Arc::default(),
        })
    }
}

#[derive(Debug)]
pub struct OllamaManager {
    config: OllamaConfig,
    tool: ServerTool,
    tx: watch::Sender<ModelStatus>,
    task: Mutex<Option<JoinHandle<()>>>,
    child: ServeChild,
    /// Where the worker logs, once it was started.
    log: Mutex<Option<LogSink>>,
}

/// The `ollama serve` this host started, while it runs. Kept across retries (a failed pull, a missed
/// `/api/ps`) and updates, so the status keeps saying this host manages it. Dropping it never stops
/// Ollama (`kill_on_drop(false)`).
type ServeChild = Arc<Mutex<Option<Child>>>;

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl OllamaManager {
    /// The manager of the host `config` is for, which installs programs for `owner` and remembers
    /// them in `store`.
    pub fn for_host(
        config: &HostConfig,
        owner: &HostEnvironment,
        store: Arc<Store>,
    ) -> Result<Self> {
        let ollama = OllamaConfig::for_host(&config.settings, &config.layout());
        let tool = ServerTool::for_host(config, &ollama, owner, store)?;
        Ok(OllamaManager::new(ollama, tool))
    }

    fn new(config: OllamaConfig, tool: ServerTool) -> Self {
        let status = ModelStatus::new(&config.origin, config.model.clone());
        OllamaManager {
            config,
            tool,
            tx: watch::Sender::new(status),
            task: Mutex::new(None),
            child: ServeChild::default(),
            log: Mutex::new(None),
        }
    }

    fn work(&self, log: LogSink) -> JoinHandle<()> {
        let worker = Worker {
            config: self.config.clone(),
            tool: self.tool.clone(),
            tx: self.tx.clone(),
            log,
            http: http_client(&self.config.timing, self.config.use_proxy),
            tag_runner: None,
            last_error: None,
            pull_failed: false,
            child: self.child.clone(),
        };
        tokio::spawn(worker.run())
    }

    /// Ends the worker. Ollama keeps running.
    async fn stop_work(&self) {
        let task = lock(&self.task).take();
        if let Some(task) = task {
            task.abort();
            // The abort is the expected error. A panic came before it, and is the caller's too.
            if let Err(ended) = task.await
                && let Ok(panic) = ended.try_into_panic()
            {
                std::panic::resume_unwind(panic);
            }
        }
    }
}

#[async_trait]
impl ModelManager for OllamaManager {
    fn start(&self, log: LogSink) {
        let mut started = lock(&self.log);
        if started.is_some() {
            log.warn(Component::Model, "model manager already started");
            return;
        }
        *lock(&self.task) = Some(self.work(log.clone()));
        *started = Some(log);
    }

    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>) {
        self.tool.failures.get_or_init(|| failures);
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        self.tx.subscribe()
    }

    fn install_holds(&self) -> InstallHolds {
        self.tool.holds.clone()
    }

    async fn shutdown(&self) {
        self.stop_work().await;
    }

    async fn pause(&self, step: String) {
        self.stop_work().await;
        self.tx.send_modify(|s| {
            s.state = ModelState::Updating { step };
            s.version = None;
            s.loaded = false;
            s.context_length = None;
        });
    }

    fn show_update(&self, step: String) {
        self.tx
            .send_modify(|s| s.state = ModelState::Updating { step });
    }

    async fn end_servers(&self, program: &Path) -> Result<()> {
        let (program, args) = (program.to_owned(), self.config.serve_args.clone());
        let timing = self.config.timing;
        let stopped = async |group| {
            stop_group(group, timing.stop_wait, timing.stop_poll).await;
        };
        let child = lock(&self.child).take();
        if let Some(mut child) = child
            && let Some(own) = child.id()
        {
            // Its group is only gone once its exit was waited for.
            let (exit, ()) = tokio::join!(child.wait(), stopped(own));
            exit.context("waiting for Ollama to end")?;
        }
        let looking = move || servers::running_from(&program, &args);
        let groups = blocking("looking for the servers", looking).await?;
        futures::future::join_all(groups.into_iter().map(stopped)).await;
        Ok(())
    }

    fn resume(&self) {
        let mut task = lock(&self.task);
        if task.is_none()
            && let Some(log) = &*lock(&self.log)
        {
            *task = Some(self.work(log.clone()));
        }
    }
}

/// The read timeout (`pull_idle_timeout`) applies from the start of a request until its headers
/// arrive, then between body chunks (it restarts whenever data arrives). Redirects are followed
/// only within the same origin.
///
/// The dependency graph has two rustls crypto providers (iroh: ring, reqwest: aws-lc-rs);
/// reqwest builds a client without a process-wide default being installed.
fn http_client(timing: &ModelTiming, use_proxy: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(timing.connect_timeout)
        .read_timeout(timing.pull_idle_timeout)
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
    let builder = if use_proxy {
        builder
    } else {
        builder.no_proxy()
    };
    builder.build().expect("reqwest client")
}

struct Worker {
    config: OllamaConfig,
    tool: ServerTool,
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
    child: ServeChild,
}

impl Worker {
    /// When Ollama stops answering, the status leaves `Ready` and this starts over after one poll
    /// interval, spawning `ollama serve` again if it can.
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
                        self.log.error(Component::Model, &message);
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
            #[expect(
                clippy::disallowed_methods,
                reason = "Ollama announces nothing: its state is read once per interval"
            )]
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

    fn owns_ollama(&self) -> bool {
        let mut started = lock(&self.child);
        let Some(child) = &mut *started else {
            return false;
        };
        let Ok(Some(status)) = child.try_wait() else {
            return true;
        };
        self.log.info(
            Component::Model,
            format!("the ollama serve this host started exited ({status})"),
        );
        *started = None;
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
        let version = match self.version().await {
            Ok(version) => {
                if first {
                    self.log.info(
                        Component::Model,
                        format!("Ollama {version} is running at {}", self.config.endpoint()),
                    );
                }
                version
            }
            // Never start or reconfigure a service EVY does not manage.
            Err(err) if self.external() => {
                return Err(format!(
                    "Ollama at {} is unavailable: {err:#}",
                    self.config.endpoint()
                ));
            }
            Err(err) => self.bring_server(&err).await?,
        };
        let managed = self.owns_ollama();
        self.update(|s| {
            s.version = Some(version);
            s.managed = managed;
        });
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

    /// Starts the Ollama of this computer, installed first when there is none, and returns its
    /// version. `err` says why no server answers.
    async fn bring_server(&mut self, err: &anyhow::Error) -> Result<String, String> {
        let program = {
            let progress = installing(&self.tx);
            let held = self.tool.lock.hold(&progress).await;
            let held = held.map_err(|e| format!("{e:#}"))?;
            if held.waited
                && let Ok(version) = self.version().await
            {
                return Ok(version);
            }
            self.tool.program(&progress, &self.log).await?
        };
        let version = match &program.version {
            Some(version) => {
                let endpoint = self.config.endpoint();
                self.log.info(
                    Component::Model,
                    format!("installed Ollama {version}, which answers at {endpoint}"),
                );
                version.clone()
            }
            None => self.serve(&program.program, err).await?,
        };
        self.tool.remember(Resolved {
            version: Some(version.clone()),
            ..program
        })?;
        Ok(version)
    }

    /// Starts `<binary> serve` and returns the version of the server that then answers.
    async fn serve(&mut self, binary: &Path, err: &anyhow::Error) -> Result<String, String> {
        self.log.info(
            Component::Model,
            format!(
                "Ollama is not answering ({err:#}); starting {} serve",
                binary.display()
            ),
        );
        self.update(|s| s.state = ModelState::Starting);
        let mut child = spawn_serve(&self.config, binary)
            .map_err(|e| format!("Could not start Ollama: {e:#}"))?;
        let version = self.wait_for_version(&mut child).await?;
        // Ours only if our `serve` is still alive; a loser of a start race exits on bind.
        let ours = matches!(child.try_wait(), Ok(None));
        if ours {
            self.log.info(
                Component::Model,
                format!(
                    "started Ollama {version} (pid {}, context {}, log {})",
                    child.id().unwrap_or_default(),
                    self.config.context_length,
                    self.config.log_path.display()
                ),
            );
            *lock(&self.child) = Some(child);
        } else {
            self.log.info(
                Component::Model,
                format!("using Ollama {version} started by someone else"),
            );
        }
        Ok(version)
    }

    async fn version(&self) -> Result<String> {
        let v: VersionResponse = self.get_json(OLLAMA.paths.version).await?;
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
    /// The loser's own `serve` fails to bind and exits, and both hosts then find the winner here.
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
                    Component::Model,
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
            #[expect(
                clippy::disallowed_methods,
                reason = "the pause between two readiness probes: whichever host starts Ollama, it only shows by answering"
            )]
            tokio::time::sleep(self.config.timing.start_poll).await;
        }
    }

    async fn ensure_model(&mut self) -> Result<(), String> {
        let model = self.config.model.clone();
        let tags: TagsResponse = self
            .get_json(OLLAMA.paths.tags)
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
                Component::Model,
                format!("{model} is missing; downloading it"),
            );
        }
        let pulled = self.pull(quiet).await;
        self.pull_failed = pulled.is_err();
        pulled.map_err(|e| format!("Could not download {model}: {e:#}"))?;
        let tags: TagsResponse = self
            .get_json(OLLAMA.paths.tags)
            .await
            .map_err(|e| format!("Could not list Ollama models: {e:#}"))?;
        let found = tags
            .find(&model)
            .ok_or_else(|| format!("Could not download {model}: missing after the pull"))?;
        self.tag_runner = found.details.as_ref().and_then(|d| d.runner.clone());
        self.log.info(
            Component::Model,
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
                self.log.info(Component::Model, format!("pull: {status}"));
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

    async fn poll(&mut self) {
        let mut ticker = tokio::time::interval(self.config.timing.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let managed = self.owns_ollama();
            self.update(|s| s.managed &= managed);
            let ps: PsResponse = match self.get_json(OLLAMA.paths.ps).await {
                Ok(ps) => ps,
                Err(err) => {
                    let message = format!("Ollama stopped answering: {err:#}");
                    self.log.warn(Component::Model, &message);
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
                    Component::Model,
                    format!(
                        "{model} loaded on {} with context {}",
                        seen.runner.as_deref().unwrap_or("an unknown runner"),
                        seen.context_length
                            .map_or_else(|| "unknown".to_string(), |c| c.to_string())
                    ),
                );
            } else if !seen.loaded && before.loaded {
                self.log.info(Component::Model, format!("{model} unloaded"));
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
    new_session(&mut cmd);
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

/// `GET /api/tags`. Also read by local intent extraction to find its own model.
#[derive(Deserialize, Default)]
pub(crate) struct TagsResponse {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
pub(crate) struct TagModel {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[cfg(feature = "test-support")]
    #[serde(default)]
    pub(crate) digest: Option<String>,
    #[serde(default)]
    details: Option<TagDetails>,
}

#[derive(Deserialize)]
struct TagDetails {
    #[serde(default)]
    runner: Option<String>,
}

impl TagsResponse {
    pub(crate) fn find(&self, model: &str) -> Option<&TagModel> {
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
            .map_or_default(|m| PsStatus {
                loaded: true,
                runner: m.runner.clone(),
                context_length: m.context_length,
            })
    }
}

/// One line of `POST /api/pull`, which answers 200 and streams NDJSON, errors included:
///
/// ```text
/// {"status":"pulling manifest"}
/// {"status":"pulling <digest>","digest":"sha256:…","total":N,"completed":M}
/// {"status":"success"}           or, still with HTTP 200:   {"error":"…"}
/// ```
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

/// What a [`NoopModelManager`] was asked, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelStep {
    Pause,
    EndServers,
    Resume,
}

#[derive(Debug)]
pub struct NoopModelManager {
    tx: watch::Sender<ModelStatus>,
    starts: AtomicUsize,
    steps: Mutex<Vec<ModelStep>>,
    failures: OnceLock<mpsc::UnboundedSender<StartFailure>>,
    holds: InstallHolds,
    pause_gate: Mutex<Option<Arc<Notify>>>,
}

impl NoopModelManager {
    pub fn new() -> Self {
        NoopModelManager::for_settings(&Settings::defaults())
    }

    pub fn for_settings(settings: &Settings) -> Self {
        let model = settings.model();
        let status = ModelStatus {
            state: ModelState::Ready,
            loaded: true,
            ..ModelStatus::new(model.ollama(), model.id().to_owned())
        };
        NoopModelManager {
            tx: watch::Sender::new(status),
            starts: AtomicUsize::new(0),
            steps: Mutex::default(),
            failures: OnceLock::new(),
            holds: InstallHolds::default(),
            pause_gate: Mutex::default(),
        }
    }

    /// The next `pause` ends once this is notified.
    pub fn hold_next_pause(&self) -> Arc<Notify> {
        lock(&self.pause_gate).insert(Arc::default()).clone()
    }

    /// Its server says it is of `version`.
    pub fn say_version(&self, version: &str) {
        self.say(|s| s.version = Some(version.to_owned()));
    }

    /// It reports its status as `change` leaves it.
    pub fn say(&self, change: impl FnOnce(&mut ModelStatus)) {
        self.tx.send_modify(change);
    }

    /// It meets `failure` of the chat store.
    pub fn meet(&self, failure: StartFailure) {
        let failures = self.failures.get().expect("nobody is told");
        crate::channel::tell(failures, failure);
    }

    pub fn steps(&self) -> Vec<ModelStep> {
        lock(&self.steps).clone()
    }

    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

impl Default for NoopModelManager {
    fn default() -> Self {
        NoopModelManager::new()
    }
}

#[async_trait]
impl ModelManager for NoopModelManager {
    fn start(&self, _log: LogSink) {
        self.starts.fetch_add(1, Ordering::SeqCst);
    }

    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>) {
        self.failures.get_or_init(|| failures);
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        self.tx.subscribe()
    }

    fn install_holds(&self) -> InstallHolds {
        self.holds.clone()
    }

    async fn shutdown(&self) {}

    async fn pause(&self, step: String) {
        lock(&self.steps).push(ModelStep::Pause);
        self.show_update(step);
        let gate = lock(&self.pause_gate).take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
    }

    fn show_update(&self, step: String) {
        self.tx
            .send_modify(|s| s.state = ModelState::Updating { step });
    }

    async fn end_servers(&self, _program: &Path) -> Result<()> {
        lock(&self.steps).push(ModelStep::EndServers);
        Ok(())
    }

    fn resume(&self) {
        lock(&self.steps).push(ModelStep::Resume);
        self.tx.send_modify(|s| s.state = ModelState::Ready);
    }
}

#[cfg(test)]
mod tests;
