//! Local model manager: the shared Ollama service.
//!
//! Ollama is **one shared local service**: two hosts on one Mac share it, so EVY stops it only to
//! update it (`servers.rs`). With EVY a **local** Ollama (loopback, http) that is there and not running is
//! started once, and EVY calls a copy of its own of the model (`copy.rs`). Whatever else is missing or
//! broken is reported, and looked at until it is there: the engine has it installed, started or
//! downloaded (`repair.rs`). Any other origin is **externally managed**: probed only. EVY never spawns,
//! pulls into or follows a redirect away from it.

pub(crate) mod answers;
pub mod check;
pub mod claude;
pub(crate) mod copy;
mod install;
mod manager;
mod noop;
mod pull;
mod repair;
mod servers;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use evy_contracts::OLLAMA;
use evy_contracts::model_failure::ModelFailure;
use tokio::process::Child;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::api::StartFailure;
use crate::api::model::{ModelState, ModelStatus};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::{Component, DataLayout, HostConfig, ModelSettings, ModelTiming, Settings};
use crate::deps::InstallHolds;
use crate::deps::environment::HostEnvironment;
use crate::deps::installs::{Installs, Look};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::deps::{self, Purpose};
use crate::disk::blocking;
use crate::log::LogSink;
use crate::process_group::new_session;
use crate::runtime::process::stop_group;
use crate::store::Store;
use answers::{PsResponse, TagsResponse, VersionResponse};
use install::{ServerTool, installing};
use manager::lock;
pub use manager::{ModelManager, ModelRepairs, Program};
pub use noop::{ModelStep, NoopModelManager};

/// Settings for [`OllamaManager`]. Tests point `origin` at an in-test HTTP server.
#[derive(Clone, Debug)]
pub struct OllamaConfig {
    pub origin: OllamaOrigin,
    pub model: String,
    /// What is called: EVY's copy of `model`, as far as is known before the server answers.
    pub called: String,
    /// What EVY's copy of the model is made with, in tokens.
    pub context_length: u64,
    /// stdout/stderr of a spawned `ollama serve`.
    pub log_path: PathBuf,
    /// `timing.pull_idle_timeout` is the HTTP client's read timeout: a pull that receives nothing
    /// (response headers included) for that long is stalled. The short calls also have their
    /// own, tighter total timeout.
    pub timing: ModelTiming,
    pub serve_args: Vec<String>,
    pub host_variable: String,
    pub use_proxy: bool,
}

impl OllamaConfig {
    pub fn for_host(settings: &Settings, layout: &DataLayout) -> Self {
        let m = settings.model();
        OllamaConfig {
            origin: m.ollama().clone(),
            model: m.base().to_owned(),
            called: m.id().to_owned(),
            context_length: m.ollama_context(),
            log_path: layout.ollama_log(),
            timing: m.timing(),
            serve_args: m.serve_args().to_vec(),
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
            // Nothing is installed for a server elsewhere.
            (
                "host".to_owned(),
                self.origin.host_port().unwrap_or_default(),
            ),
            ("host_variable".to_owned(), self.host_variable.clone()),
            ("log".to_owned(), self.log_path.display().to_string()),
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
        let holds = InstallHolds::default();
        Ok(ServerTool {
            name,
            installs: installs_for(name, config, ollama, owner, &holds)?,
            holds,
            lock: registry.install_lock(config, owner)?,
            store,
            failures: Arc::default(),
            owner: owner.clone(),
        })
    }

    /// The same tool for the server of `ollama`.
    fn at(&self, config: &HostConfig, ollama: &OllamaConfig) -> Result<ServerTool> {
        Ok(ServerTool {
            installs: installs_for(self.name, config, ollama, &self.owner, &self.holds)?,
            ..self.clone()
        })
    }
}

/// The installs of the tool `name`, whose server is the one of `ollama`.
fn installs_for(
    name: &str,
    config: &HostConfig,
    ollama: &OllamaConfig,
    owner: &HostEnvironment,
    holds: &InstallHolds,
) -> Result<Installs> {
    let registry = deps::registry()?;
    let provider = registry.system_tool(name, config, owner, ollama.install_values())?;
    let settings = config.settings.install();
    let named = (name, registry.label(name)?);
    Ok(Installs::new(named, Arc::new(provider), settings, holds))
}

#[derive(Debug)]
pub struct OllamaManager {
    bound: Mutex<Bound>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Whether a server can be started, as it was when none answered last.
    program: Arc<Mutex<Program>>,
    /// Where the worker logs, once it was started.
    log: Mutex<Option<LogSink>>,
    /// Nothing manages the server any more.
    closed: AtomicBool,
}

/// The server and the model that are managed, until [`ModelManager::rebind`] names others.
#[derive(Clone, Debug)]
struct Bound {
    config: OllamaConfig,
    tool: ServerTool,
    /// Each has its own, so what is still said of others reaches nobody.
    tx: watch::Sender<ModelStatus>,
    child: ServeChild,
}

/// The `ollama serve` this host started, while it runs. Kept across repairs and updates, so the status
/// keeps saying this host manages it. Dropping it never stops Ollama (`kill_on_drop(false)`).
type ServeChild = Arc<Mutex<Option<Child>>>;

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
        OllamaManager {
            bound: Mutex::new(Bound::new(config, tool)),
            task: Mutex::new(None),
            program: Arc::new(Mutex::new(Program::Missing)),
            log: Mutex::new(None),
            closed: AtomicBool::new(false),
        }
    }

    fn bound(&self) -> Bound {
        lock(&self.bound).clone()
    }

    fn worker(&self, log: LogSink) -> Worker {
        self.worker_of(self.bound(), log)
    }

    fn worker_of(&self, bound: Bound, log: LogSink) -> Worker {
        let Bound {
            config,
            tool,
            tx,
            child,
        } = bound;
        Worker {
            http: http_client(
                &config.timing,
                config.timing.pull_idle_timeout,
                config.use_proxy,
            ),
            config,
            tool,
            tx,
            log,
            tag_runner: None,
            digest: None,
            last_error: None,
            program: self.program.clone(),
            child,
        }
    }

    /// The status, as `change` leaves it.
    fn say(&self, change: impl FnOnce(&mut ModelStatus)) {
        lock(&self.bound).tx.send_modify(change);
    }

    /// Manages the server from now on, unless that goes on or was ended for good. `may_start`: a server
    /// that does not run is started, once.
    fn manage(&self, may_start: bool) {
        let mut task = lock(&self.task);
        if task.is_some() || self.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(log) = lock(&self.log).clone() else {
            return;
        };
        self.say(|s| s.state = ModelState::Checking);
        *task = Some(tokio::spawn(self.worker(log).run(may_start)));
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

impl Bound {
    fn new(config: OllamaConfig, tool: ServerTool) -> Bound {
        let status = ModelStatus::new(&config.origin, config.called.clone());
        Bound {
            config,
            tool,
            tx: watch::Sender::new(status),
            child: ServeChild::default(),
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
        *started = Some(log);
        drop(started);
        self.manage(true);
    }

    fn repairs(self: Arc<Self>) -> Option<Arc<dyn ModelRepairs>> {
        let local = self.bound().config.origin.management() == OllamaManagement::Local;
        let repairs: Arc<dyn ModelRepairs> = self;
        local.then_some(repairs)
    }

    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>) {
        self.bound().tool.failures.get_or_init(|| failures);
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        lock(&self.bound).tx.subscribe()
    }

    fn install_holds(&self) -> InstallHolds {
        self.bound().tool.holds
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop_work().await;
    }

    async fn pause(&self, step: String) {
        self.stop_work().await;
        self.say(|s| {
            s.state = ModelState::Updating { step };
            s.version = None;
            s.loaded = false;
            s.context_length = None;
        });
    }

    fn show_update(&self, step: String) {
        self.say(|s| s.state = ModelState::Updating { step });
    }

    async fn end_servers(&self, program: &Path) -> Result<()> {
        let Bound { config, child, .. } = self.bound();
        let (program, args) = (program.to_owned(), config.serve_args);
        let timing = config.timing;
        let stopped = async |group| {
            stop_group(group, timing.stop_wait, timing.stop_poll).await;
        };
        let child = lock(&child).take();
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
        self.manage(true);
    }

    fn rebind(&self, config: &HostConfig) -> Result<()> {
        let ollama = OllamaConfig::for_host(&config.settings, &config.layout());
        {
            let mut bound = lock(&self.bound);
            let tool = bound.tool.at(config, &ollama)?;
            let mut next = Bound::new(ollama, tool);
            if next.config.origin == bound.config.origin {
                next.child = bound.child.clone();
            }
            *bound = next;
        }
        // Its last words are of what it managed, and reach nobody.
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        self.manage(true);
        Ok(())
    }

    async fn callable(&self, model: &ModelSettings) -> Result<String, ModelFailure> {
        if model.ollama().management() == OllamaManagement::External {
            return Ok(model.base().to_owned());
        }
        let bound = self.bound();
        let config = OllamaConfig {
            origin: model.ollama().clone(),
            model: model.base().to_owned(),
            called: model.id().to_owned(),
            ..bound.config
        };
        let log = lock(&self.log).clone().unwrap_or_else(LogSink::discard);
        let mut worker = self.worker_of(Bound::new(config, bound.tool), log);
        if worker.version().await.is_err() {
            return Err(ModelFailure::silent(&worker.config.endpoint()));
        }
        worker.called().await
    }
}

/// `read_timeout` applies from the start of a request until its headers
/// arrive, then between body chunks (it restarts whenever data arrives). Redirects are followed
/// only within the same origin.
///
/// The dependency graph has two rustls crypto providers (iroh: ring, reqwest: aws-lc-rs);
/// reqwest builds a client without a process-wide default being installed.
fn http_client(timing: &ModelTiming, read_timeout: Duration, use_proxy: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(timing.connect_timeout)
        .read_timeout(read_timeout)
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
    /// Of the model as EVY calls it.
    digest: Option<String>,
    /// The last failure (`None` once Ollama is up), which is not logged again.
    last_error: Option<ModelFailure>,
    program: Arc<Mutex<Program>>,
    child: ServeChild,
}

impl Worker {
    /// After a failure this only looks. It goes on once what was missing is there.
    async fn run(mut self, mut may_start: bool) {
        loop {
            let failure = match self.bring_up(may_start).await {
                Ok(()) => {
                    self.last_error = None;
                    self.poll().await
                }
                Err(failure) => failure,
            };
            may_start = false;
            self.failed(&failure).await;
            self.until_there(&failure).await;
        }
    }

    async fn failed(&mut self, failure: &ModelFailure) {
        if self.last_error.as_ref() != Some(failure) {
            let line = format!("the model server or its model: {}", failure.text());
            self.log.error(Component::Model, line);
        }
        self.last_error = Some(failure.clone());
        if matches!(failure, ModelFailure::ServerUnreachable { .. }) && !self.external() {
            let program = match self.tool.installs.look(&[]).await {
                Ok(Look::Found(_)) => Program::Found,
                Ok(Look::Missing | Look::Held(_)) => Program::Missing,
                Err(e) => Program::Unusable(format!("{e:#}")),
            };
            *lock(&self.program) = program;
        }
        self.update(|s| {
            s.state = ModelState::Failed(failure.clone());
            s.loaded = false;
            s.context_length = None;
        });
    }

    /// Looks at each interval, and returns once what `failure` misses is there, or its server is gone.
    async fn until_there(&self, failure: &ModelFailure) {
        let mut ticker = tokio::time::interval(self.config.timing.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let managed = self.owns_ollama();
            self.update(|s| s.managed &= managed);
            let tags = self.tags().await;
            let changed = match (failure, tags) {
                (ModelFailure::ServerUnreachable { .. }, tags) => tags.is_ok(),
                (_, Err(_)) => true,
                (ModelFailure::ModelMissing { .. }, Ok(tags)) => {
                    tags.find(&self.config.model).is_some()
                }
                // Only a repair changes the others.
                (_, Ok(_)) => false,
            };
            if changed {
                return;
            }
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

    /// Makes sure that Ollama answers, has the model and has EVY's copy of it. Keeps [`Worker::child`]
    /// up to date.
    async fn bring_up(&mut self, may_start: bool) -> Result<(), ModelFailure> {
        // The serve this host started may have exited: publish that before anything below can fail.
        let managed = self.owns_ollama();
        self.update(|s| s.managed = managed);
        let version = match self.version().await {
            Ok(version) => {
                let line = format!("Ollama {version} is running at {}", self.config.endpoint());
                self.log.info(Component::Model, line);
                version
            }
            // Never start or reconfigure a service EVY does not manage.
            Err(err) if self.external() => {
                return Err(unreachable(format!(
                    "Ollama at {} is unavailable: {err:#}",
                    self.config.endpoint()
                )));
            }
            Err(err) if may_start => {
                let progress = installing(&self.tx);
                let started = self.start_server(&progress, &err).await;
                started.map_err(|e| unreachable(format!("{e:#}")))?
            }
            Err(_) => return Err(ModelFailure::silent(&self.config.endpoint())),
        };
        *lock(&self.program) = Program::Found;
        let managed = self.owns_ollama();
        self.update(|s| {
            s.version = Some(version);
            s.managed = managed;
        });
        let called = self.called().await?;
        let runner = self.tag_runner.clone();
        self.update(|s| {
            s.model = called;
            s.state = ModelState::Ready;
            if !s.loaded {
                s.runner = runner;
            }
        });
        Ok(())
    }

    /// How EVY calls the model, which has to be there: on this computer by the name of its copy.
    async fn called(&mut self) -> Result<String, ModelFailure> {
        let Some(tags) = self.find_model().await? else {
            return Err(ModelFailure::ModelMissing {
                address: self.config.endpoint(),
                model: self.config.model.clone(),
            });
        };
        if self.external() {
            let found = tags.find(&self.config.model);
            self.digest = found.and_then(|found| found.digest.clone());
            return Ok(self.config.model.clone());
        }
        let copy = self.ensure_copy(false).await;
        let copy = copy.map_err(|e| ModelFailure::CopyNotMade {
            why: format!("{e:#}"),
        })?;
        self.digest = Some(copy.digest);
        Ok(copy.name)
    }

    /// Starts the server of the program that is on this computer, and returns its version. `err` says
    /// why no server answers. It installs nothing.
    async fn start_server(
        &mut self,
        progress: &ProgressSink,
        err: &anyhow::Error,
    ) -> Result<String> {
        let found = {
            let held = self.tool.lock.hold(progress).await?;
            if held.waited
                && let Ok(version) = self.version().await
            {
                return Ok(version);
            }
            self.tool.installs.look(&[]).await?
        };
        let Look::Found(program) = found else {
            anyhow::bail!(ModelFailure::silent(&self.config.endpoint()).text());
        };
        let version = self.serve(&program.program, err).await?;
        self.tool.remember(Resolved {
            version: Some(version.clone()),
            ..program
        })?;
        Ok(version)
    }

    /// Starts `<binary> serve` and returns the version of the server that then answers.
    async fn serve(&mut self, binary: &Path, err: &anyhow::Error) -> Result<String> {
        self.log.info(
            Component::Model,
            format!(
                "Ollama is not answering ({err:#}); starting {} serve",
                binary.display()
            ),
        );
        self.update(|s| s.state = ModelState::Starting);
        let mut child = spawn_serve(&self.config, binary).context("Ollama could not be started")?;
        let version = self.wait_for_version(&mut child).await?;
        // Ours only if our `serve` is still alive; a loser of a start race exits on bind.
        let ours = matches!(child.try_wait(), Ok(None));
        if ours {
            self.log.info(
                Component::Model,
                format!(
                    "started Ollama {version} (pid {}, log {})",
                    child.id().unwrap_or_default(),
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
    async fn wait_for_version(&self, child: &mut Child) -> Result<String> {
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
                anyhow::bail!(
                    "Ollama did not start within {} s (see {})",
                    self.config.timing.start_timeout.as_secs(),
                    self.config.log_path.display()
                );
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "the pause between two readiness probes: whichever host starts Ollama, it only shows by answering"
            )]
            tokio::time::sleep(self.config.timing.start_poll).await;
        }
    }

    /// The base model, or the named one on another computer, as the server lists it now.
    async fn find_model(&mut self) -> Result<Option<TagsResponse>, ModelFailure> {
        let tags = self.tags().await;
        let tags = tags.map_err(|e| unreachable(format!("{e:#}")))?;
        let Some(found) = tags.find(&self.config.model) else {
            return Ok(None);
        };
        self.tag_runner = found.details.as_ref().and_then(|d| d.runner.clone());
        Ok(Some(tags))
    }

    /// Follows what is loaded, until the server stops answering.
    async fn poll(&mut self) -> ModelFailure {
        let mut ticker = tokio::time::interval(self.config.timing.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let managed = self.owns_ollama();
            self.update(|s| s.managed &= managed);
            let ps: PsResponse = match self.get_json(OLLAMA.paths.ps).await {
                Ok(ps) => ps,
                // Ollama says what is loaded only once a load has ended, and its version all the while.
                Err(err) if timed_out(&err) && self.version().await.is_ok() => continue,
                Err(err) => {
                    self.log.warn(
                        Component::Model,
                        format!("Ollama stopped answering: {err:#}"),
                    );
                    return ModelFailure::silent(&self.config.endpoint());
                }
            };
            let before = self.tx.borrow().clone();
            let model = &before.model;
            let seen = ps.status_of(model, self.digest.as_deref());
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

fn timed_out(err: &anyhow::Error) -> bool {
    err.downcast_ref().is_some_and(reqwest::Error::is_timeout)
}

fn unreachable(why: String) -> ModelFailure {
    ModelFailure::ServerUnreachable { why }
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
        .env(&config.host_variable, host_port)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .kill_on_drop(false);
    new_session(&mut cmd);
    cmd.spawn()
        .with_context(|| format!("spawning {} serve", binary.display()))
}

#[cfg(test)]
mod tests;
