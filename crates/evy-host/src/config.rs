//! Host configuration, data-directory layout, the single-process lock and the secret key.
//!
//! [`Settings`] is the resolved, immutable configuration snapshot: packaged defaults from
//! `config/*.json` ([`defaults`]), overridden by the allowlisted environment variables
//! ([`environment`]), validated and derived into URLs ([`endpoints`]) once, at the application
//! boundary. [`HostConfig`] carries it; each component receives only the part it uses.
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
//! permissions/                  owner-only (0700), never mounted into a runtime
//! permissions/permissions.sqlite3   grants, operation records and audit history
//! policies/<runtime>-<digest>/  a staged runtime gate, mounted read-only into its runtime only
//! ```
//!
//! The names above come from `config/host.json`.

pub(crate) mod defaults;
pub mod endpoints;
pub mod environment;
pub mod limits;
pub mod operational;
pub mod os;
pub mod timing;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use data_encoding::{HEXLOWER, HEXLOWER_PERMISSIVE};
use iroh::SecretKey;
use serde::Deserialize;
use url::Url;

use crate::runtime::RuntimeKind;
use crate::runtime::policy::ToolGroup;
use defaults::{EnvTarget, HOST, MODEL};
use endpoints::{Gateway, OllamaOrigin};
pub use environment::Environment;
pub use limits::Limits;
pub use operational::Component;
pub use operational::{
    AcpSettings, ApprovalSettings, DockerTiming, EngineSettings, HermesLifecycle, HostRankSettings,
    IntentMode, IntentSettings, Operational, PermissionSettings, PiLifecycle, SchedulerSettings,
    StoreSettings, SyncSettings,
};
pub use os::{Os, PerOs};
pub use timing::Timing;

/// Everything a host needs to start. Built by the desktop CLI (or tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    /// Display name (`--name`), shown in the window title and sent to peers.
    pub name: String,
    /// `--data-dir`, else `EVY_DATA_DIR`, else [`HostSettings::data_dir`].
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
    /// The resolved configuration snapshot (packaged defaults unless set with
    /// [`HostConfig::with_settings`]).
    pub settings: Arc<Settings>,
}

impl HostConfig {
    /// A host on packaged defaults: no environment overrides.
    pub fn new(name: impl Into<String>, data_dir: impl Into<PathBuf>) -> Self {
        HostConfig {
            name: name.into(),
            data_dir: data_dir.into(),
            peers: Vec::new(),
            peer_addrs: BTreeMap::new(),
            runtime: None,
            no_relay: false,
            sync_bind: None,
            settings: Arc::new(Settings::defaults()),
        }
    }

    /// Use a resolved snapshot (from [`Settings::resolve`]).
    pub fn with_settings(mut self, settings: Settings) -> Self {
        self.settings = Arc::new(settings);
        self
    }

    pub fn layout(&self) -> DataLayout {
        DataLayout::new(&self.data_dir)
    }

    /// Checks made before the engine creates any state.
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("the host name must not be empty");
        }
        if self.data_dir.as_os_str().is_empty() {
            bail!("the data directory must not be empty");
        }
        self.settings.validate()
    }
}

/// The resolved configuration: packaged defaults for one [`Os`], with environment overrides
/// applied, validated. Immutable; built once by [`Settings::resolve`]. Changes take effect on
/// restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    host: HostSettings,
    model: ModelSettings,
    docker: DockerSettings,
    tools: ToolSettings,
    timing: Timing,
    views: operational::Views,
    classifier: ClassifierSettings,
    live_scenes: bool,
    /// The native tool groups each runtime may use behind EVY's gate (`native_tools` in
    /// `config/host.json`, packaged with `files`).
    native_tools: BTreeMap<RuntimeKind, Vec<ToolGroup>>,
    warnings: Vec<String>,
}

/// Configured classifier mode. Turns currently use only the permission rules in either mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClassifierMode {
    Off,
    Shadow,
}

/// The `classifier` section of `config/host.json`: the optional CatBoost permission classifier.
/// Relative paths are inside the data directory. A missing bundle or native library, or a build
/// without the `permission-catboost` feature, leaves `shadow` behaving as `off`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifierSettings {
    pub mode: ClassifierMode,
    /// The exported bundle directory (`manifest.json` and one model per head).
    pub bundle: PathBuf,
    /// The pinned CatBoost model library, loaded at runtime.
    pub library: PathBuf,
    /// Bound on one prediction, queueing included. A later result is dropped.
    #[serde(rename = "timeout_ms", deserialize_with = "operational::millis")]
    pub timeout: Duration,
    /// Predictions that may wait for the worker; one more is refused, never queued.
    pub queue: usize,
    /// Largest manifest or model file read.
    pub max_file_bytes: u64,
}

impl ClassifierSettings {
    /// The bundle directory for a host whose data directory is `data_dir`.
    #[cfg(any(test, feature = "permission-catboost"))]
    pub(crate) fn bundle_dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join(&self.bundle)
    }

    /// The native library for a host whose data directory is `data_dir`.
    #[cfg(any(test, feature = "permission-catboost"))]
    pub(crate) fn library_path(&self, data_dir: &Path) -> PathBuf {
        data_dir.join(&self.library)
    }

    /// Nonempty paths and a nonzero timeout, queue and file bound.
    pub fn validate(&self) -> Result<()> {
        if self.bundle.as_os_str().is_empty() || self.library.as_os_str().is_empty() {
            bail!("the classifier bundle and library paths must not be empty");
        }
        if self.timeout.is_zero() {
            bail!("the classifier timeout must be above zero");
        }
        if self.queue == 0 {
            bail!("the classifier queue must hold at least one prediction");
        }
        if self.max_file_bytes == 0 {
            bail!("the classifier file limit must be above zero");
        }
        Ok(())
    }
}

/// Limits of the MCP tool server and of the private permission route beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolSettings {
    pub limits: limits::ToolLimits,
    /// How long a request body may take to arrive.
    pub body_wait: Duration,
    /// How long a call waits for the engine: an MCP tool call, and a gate's `claim` or
    /// `complete`.
    pub tool_wait: Duration,
    /// How long a gate's `prepare` may stay open for the decision. The owner may be answering a
    /// question, so it is the approval timeout plus the grace: the engine's own expiry always
    /// answers first, and each question is capped at the time left after that grace.
    pub prepare_wait: Duration,
}

/// Host defaults that do not depend on the model or Docker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSettings {
    name: String,
    data_dir: PathBuf,
    runtime_fallback: RuntimeKind,
    tool_bind: SocketAddr,
}

impl HostSettings {
    /// The host name when `--name` is not given.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `EVY_DATA_DIR`, else on Linux an absolute `$XDG_DATA_HOME` plus the packaged suffix, else
    /// `$HOME` plus the path for this operating system.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The runtime used when neither `--runtime` nor a saved selection says otherwise.
    pub fn runtime_fallback(&self) -> RuntimeKind {
        self.runtime_fallback
    }

    /// Where the MCP tool server listens (loopback; port zero lets the OS pick).
    pub fn tool_bind(&self) -> SocketAddr {
        self.tool_bind
    }
}

/// Everything about the model and the Ollama service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSettings {
    id: String,
    reasoning_effort: String,
    ollama: OllamaOrigin,
    container_base: Url,
    ollama_context: u64,
    pi_context: u64,
    hermes_minimum: u64,
    timing: ModelTiming,
    binary_candidates: Vec<PathBuf>,
    serve_args: Vec<String>,
    context_variable: String,
    host_variable: String,
    use_proxy: bool,
    not_installed: String,
}

/// Timings of the model manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelTiming {
    /// Bound for short calls (`/api/version`, `/api/tags`, `/api/ps`).
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    /// A pull that receives nothing for this long is stalled (the client's read timeout).
    pub pull_idle_timeout: Duration,
    /// Gap between version checks while waiting for a spawned `ollama serve`.
    pub start_poll: Duration,
    /// `/api/ps` poll and retry interval.
    pub poll_interval: Duration,
    /// How long to wait for `/api/version` after spawning `ollama serve`.
    pub start_timeout: Duration,
}

impl ModelSettings {
    /// The Ollama model both runtimes use.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Display name: the model id, so a profile never shows one model under another's name.
    /// Presentation only: identities and history hashes never include it.
    pub fn label(&self) -> &str {
        &self.id
    }

    /// The reasoning effort both runtime profiles request.
    pub fn reasoning_effort(&self) -> &str {
        &self.reasoning_effort
    }

    /// The origin EVY's own requests use.
    pub fn ollama(&self) -> &OllamaOrigin {
        &self.ollama
    }

    /// The OpenAI-compatible base both runtime profiles use.
    pub fn container_base(&self) -> &Url {
        &self.container_base
    }

    /// Context a managed Ollama serves and Hermes is configured with.
    pub fn ollama_context(&self) -> u64 {
        self.ollama_context
    }

    /// Context window Pi plans for.
    pub fn pi_context(&self) -> u64 {
        self.pi_context
    }

    pub fn timing(&self) -> ModelTiming {
        self.timing
    }

    /// `EVY_OLLAMA`, every `PATH` entry, then the packaged install locations; first file wins.
    pub fn binary_candidates(&self) -> &[PathBuf] {
        &self.binary_candidates
    }

    pub fn serve_args(&self) -> &[String] {
        &self.serve_args
    }

    /// Child variable carrying [`ModelSettings::ollama_context`] to a spawned `ollama serve`.
    pub fn context_variable(&self) -> &str {
        &self.context_variable
    }

    /// Child variable carrying the listen address to a spawned `ollama serve`.
    pub fn host_variable(&self) -> &str {
        &self.host_variable
    }

    pub fn use_proxy(&self) -> bool {
        self.use_proxy
    }

    /// `ModelState::Failed` text when there is neither a running Ollama nor a binary to start.
    pub fn not_installed(&self) -> &str {
        &self.not_installed
    }
}

/// How a runtime container is attached to the network.
///
/// `bridge` is Docker's network, where loopback is the container itself. `host` shares this
/// machine's network, including loopback, so the tool server can stay bound there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockerNetwork {
    Bridge,
    Host,
}

/// Container networking and the Docker executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerSettings {
    gateway: Gateway,
    network: DockerNetwork,
    binary_candidates: Vec<PathBuf>,
    cli: DockerCli,
}

/// How EVY runs the `docker` CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerCli {
    /// Set on every invocation.
    pub environment: Vec<(String, String)>,
    /// Added for `docker build`.
    pub build_environment: Vec<(String, String)>,
    pub timing: DockerTiming,
    pub limits: limits::DockerLimits,
}

impl DockerSettings {
    /// How a container reaches this machine (MCP and the derived Ollama URL).
    pub fn gateway(&self) -> &Gateway {
        &self.gateway
    }

    pub fn network(&self) -> DockerNetwork {
        self.network
    }

    /// `EVY_DOCKER`, every `PATH` entry, the packaged locations below `HOME`, then the packaged
    /// install locations; the first executable file wins.
    pub fn binary_candidates(&self) -> &[PathBuf] {
        &self.binary_candidates
    }

    pub fn cli(&self) -> &DockerCli {
        &self.cli
    }
}

impl Settings {
    /// Packaged defaults for this build's OS, with no environment at all.
    pub fn defaults() -> Settings {
        Self::defaults_for(Os::current().expect("this operating system is supported"))
    }

    /// Packaged defaults for `os`, with no environment at all.
    ///
    /// Tests use this to assert every OS's expectations on either platform.
    pub fn defaults_for(os: Os) -> Settings {
        Self::resolve_for(os, &Environment::empty()).expect("packaged defaults are valid")
    }

    /// The same settings with another intent mode (tests and benchmarks of covered requests).
    pub fn with_intent_mode(mut self, mode: IntentMode) -> Self {
        self.views.engine.intent.mode = mode;
        self
    }

    /// Packaged defaults for this build's OS, with per-host timings and limits.
    pub fn defaults_with(adjust: impl FnOnce(&mut Operational)) -> Result<Self> {
        Self::resolve_with(Os::current()?, &Environment::empty(), adjust)
    }

    /// Packaged defaults for this build's OS, overridden by `env`. Fails, naming the variable,
    /// on any invalid override, before anything is created.
    pub fn resolve(env: &Environment) -> Result<Settings> {
        Self::resolve_for(Os::current()?, env)
    }

    /// [`Settings::resolve`] for a chosen OS, so a test can assert both platforms here.
    pub fn resolve_for(os: Os, env: &Environment) -> Result<Settings> {
        Self::resolve_with(os, env, |_| {})
    }

    /// Apply per-host adjustments before deriving any of the component settings for `os`.
    pub(crate) fn resolve_with(
        os: Os,
        env: &Environment,
        adjust: impl FnOnce(&mut Operational),
    ) -> Result<Self> {
        use environment::{flag, model, name, tokens};
        environment::check_mapping()?;
        let mut warnings = Vec::new();
        let mut operational = operational::PACKAGED.clone();
        adjust(&mut operational);
        operational.validate()?;
        let views = operational.views(os);

        let home = env.system_path(EnvTarget::Home);
        let search_path = env.search_path(EnvTarget::SearchPath);
        let data_dir = data_directory(os, env, home.as_deref())?;
        let tool_bind = SocketAddr::new(HOST.loopback, HOST.tool_server.port);
        let host = HostSettings {
            name: HOST.name.clone(),
            data_dir,
            runtime_fallback: HOST.runtime_fallback,
            tool_bind,
        };

        let allow_custom = flag(env, EnvTarget::AllowCustomGateway)?.unwrap_or(false);
        let network = *defaults::DOCKER.network.get(os);
        let (gateway_name, gateway_value) = match env.text(EnvTarget::DockerGateway)? {
            Some((n, v)) => (n, v),
            None => {
                let name = match network {
                    DockerNetwork::Host => "config/host.json loopback",
                    DockerNetwork::Bridge => "config/docker.json gateway",
                };
                (name, endpoints::default_gateway(os))
            }
        };
        let (gateway, warning) =
            endpoints::parse_gateway(gateway_name, &gateway_value, allow_custom, os)?;
        warnings.extend(warning);
        let docker_binary = &defaults::DOCKER.binary;
        let mut docker_candidates: Vec<PathBuf> =
            env.path(EnvTarget::DockerBinary)?.into_iter().collect();
        docker_candidates.extend(
            search_path
                .iter()
                .map(|dir| dir.join(&docker_binary.executable)),
        );
        if let Some(home) = home {
            docker_candidates.extend(
                docker_binary
                    .home_relative_dirs
                    .iter()
                    .map(|dir| home.join(dir).join(&docker_binary.executable)),
            );
        }
        docker_candidates.extend(installed(
            &docker_binary.install_dirs,
            &docker_binary.executable,
        ));
        let pairs = |map: &std::collections::BTreeMap<String, String>| {
            map.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>()
        };
        let docker = DockerSettings {
            gateway,
            network,
            binary_candidates: docker_candidates,
            cli: DockerCli {
                environment: pairs(&defaults::DOCKER.cli_environment),
                build_environment: pairs(&defaults::DOCKER.build_environment),
                timing: DockerTiming {
                    command_timeout: operational.timing.command_timeout,
                    run_timeout: operational.timing.startup_timeout,
                    stop_margin: operational.timing.command_timeout,
                },
                limits: operational.limits.docker,
            },
        };

        let ollama = match env.text(EnvTarget::OllamaUrl)? {
            Some((n, v)) => endpoints::parse_ollama_origin(n, &v)?,
            None => {
                endpoints::parse_ollama_origin("config/model.json ollama_url", &MODEL.ollama_url)?
            }
        };
        let container_base = match env.text(EnvTarget::DockerOllamaUrl)? {
            Some((n, v)) => endpoints::parse_container_base(
                n,
                &v,
                &MODEL.container_api_path,
                allow_custom,
                os,
                &ollama,
            )?,
            None => endpoints::derive_container_base(
                &ollama,
                &docker.gateway,
                docker.network,
                &MODEL.container_api_path,
            ),
        };
        let id = model(env, EnvTarget::Model)?.unwrap_or_else(|| MODEL.model.ids.get(os).clone());
        let ollama_context =
            tokens(env, EnvTarget::OllamaContextLength)?.unwrap_or(MODEL.context.ollama_tokens);
        // Pi plans for the whole window Ollama serves unless told to use less.
        let pi_context = tokens(env, EnvTarget::PiContextLength)?.unwrap_or(ollama_context);
        let timing = model_timing(&operational.timing);
        let mut binary_candidates: Vec<PathBuf> =
            env.path(EnvTarget::OllamaBinary)?.into_iter().collect();
        binary_candidates.extend(
            search_path
                .iter()
                .map(|dir| dir.join(&MODEL.binary.executable)),
        );
        binary_candidates.extend(installed(
            &MODEL.binary.install_dirs,
            &MODEL.binary.executable,
        ));
        let model = ModelSettings {
            id,
            reasoning_effort: MODEL.model.reasoning_effort.clone(),
            ollama,
            container_base,
            ollama_context,
            pi_context,
            hermes_minimum: MODEL.context.hermes_minimum_tokens,
            timing,
            binary_candidates,
            serve_args: MODEL.binary.serve_args.clone(),
            context_variable: MODEL.binary.context_variable.clone(),
            host_variable: MODEL.binary.host_variable.clone(),
            use_proxy: MODEL.use_proxy,
            not_installed: MODEL.not_installed.clone(),
        };

        let tools = tool_settings(&operational);
        defaults::DEV.validate()?;
        for target in [EnvTarget::DevASyncPort, EnvTarget::DevBSyncPort] {
            environment::port(env, target)?;
        }
        let settings = Settings {
            host,
            model,
            docker,
            tools,
            timing: operational.timing,
            views,
            classifier: HOST.classifier.clone(),
            live_scenes: flag(env, EnvTarget::LiveScenes)?.unwrap_or(false),
            native_tools: HOST.native_tools.clone(),
            warnings,
        };
        settings.validate().map_err(|e| {
            // Name the variables that feed the failed check.
            anyhow!(
                "{e:#} (check {} and {})",
                name(EnvTarget::OllamaContextLength),
                name(EnvTarget::PiContextLength)
            )
        })?;
        Ok(settings)
    }

    /// Check the tool bind address, the intent model name, the native tool groups, the classifier
    /// and the model context budgets.
    pub fn validate(&self) -> Result<()> {
        let m = &self.model;
        for (kind, groups) in &self.native_tools {
            crate::runtime::policy::check_groups(*kind, groups)?;
        }
        crate::runtime::profiles::check_hermes_approvals(self.tools.prepare_wait)?;
        if !self.host.tool_bind.ip().is_loopback() {
            bail!("the tool server must bind a loopback address");
        }
        self.classifier.validate()?;
        let intent = &self.views.engine.intent.model;
        if intent.is_empty() || intent.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("the intent model must be an Ollama model name such as name:tag, without spaces");
        }
        if m.ollama_context < m.hermes_minimum {
            bail!(
                "the Ollama context of {} tokens is below the {} tokens Hermes requires",
                m.ollama_context,
                m.hermes_minimum
            );
        }
        if m.pi_context > m.ollama_context {
            bail!(
                "Pi's context of {} tokens exceeds the {} tokens Ollama serves",
                m.pi_context,
                m.ollama_context
            );
        }
        let budget = crate::runtime::profiles::pi_budget();
        if budget.max_output >= m.pi_context {
            bail!(
                "Pi's output limit of {} tokens does not fit its {}-token context",
                budget.max_output,
                m.pi_context
            );
        }
        let kept = budget
            .reserve
            .checked_add(budget.keep_recent)
            .ok_or_else(|| anyhow!("Pi's compaction budgets overflow"))?;
        if kept >= m.pi_context {
            bail!(
                "Pi's compaction reserve and retained tokens ({kept}) leave no room for input in its {}-token context",
                m.pi_context
            );
        }
        Ok(())
    }

    pub fn host(&self) -> &HostSettings {
        &self.host
    }

    pub fn model(&self) -> &ModelSettings {
        &self.model
    }

    pub fn docker(&self) -> &DockerSettings {
        &self.docker
    }

    pub fn engine(&self) -> &EngineSettings {
        &self.views.engine
    }

    pub fn sync(&self) -> &SyncSettings {
        &self.views.sync
    }

    pub fn pi(&self) -> &PiLifecycle {
        &self.views.pi
    }

    pub fn hermes(&self) -> &HermesLifecycle {
        &self.views.hermes
    }

    /// The optional permission classifier.
    pub fn classifier(&self) -> &ClassifierSettings {
        &self.classifier
    }

    /// The shared timing every view is derived from.
    pub fn timing(&self) -> &Timing {
        &self.timing
    }

    /// Whether the screenshot harness should start real engines.
    pub fn live_scenes(&self) -> bool {
        self.live_scenes
    }

    /// The native tool groups `kind` may use, behind EVY's gate. The packaged settings give
    /// `files`; an empty list means the runtime's native tools are off.
    pub fn native_tools(&self, kind: RuntimeKind) -> &[ToolGroup] {
        self.native_tools.get(&kind).map_or(&[], Vec::as_slice)
    }

    /// The same settings with `kind`'s native tool groups replaced, validated. How a test or a
    /// release check switches a group on or off without changing the packaged default.
    pub fn with_native_tools(
        mut self,
        kind: RuntimeKind,
        groups: &[ToolGroup],
    ) -> Result<Settings> {
        self.native_tools.insert(kind, groups.to_vec());
        self.validate()?;
        Ok(self)
    }

    pub fn tools(&self) -> ToolSettings {
        self.tools
    }

    /// Accepted but noteworthy choices (a custom gateway), for the host log.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The sync socket for a fixed `--sync-port`.
    pub fn fixed_sync_bind(&self, port: u16) -> SocketAddr {
        SocketAddr::new(self.views.sync.fixed_port_bind, port)
    }

    /// The value `.env.example` shows for a variable (`None`: no packaged value).
    pub(crate) fn example_default(&self, target: EnvTarget) -> Option<String> {
        match target {
            EnvTarget::DockerGateway => Some(self.docker.gateway.to_string()),
            EnvTarget::OllamaUrl => Some(self.model.ollama.base()),
            EnvTarget::DockerOllamaUrl => Some(self.model.container_base.to_string()),
            EnvTarget::AllowCustomGateway => Some(false.to_string()),
            EnvTarget::Model => Some(self.model.id.clone()),
            EnvTarget::OllamaContextLength => Some(self.model.ollama_context.to_string()),
            EnvTarget::PiContextLength => Some(self.model.pi_context.to_string()),
            EnvTarget::DevASyncPort => defaults::DEV.port(0).map(|port| port.to_string()),
            EnvTarget::DevBSyncPort => defaults::DEV.port(1).map(|port| port.to_string()),
            EnvTarget::LiveScenes => Some(false.to_string()),
            EnvTarget::DataDir
            | EnvTarget::DataHome
            | EnvTarget::DockerBinary
            | EnvTarget::OllamaBinary
            | EnvTarget::Home
            | EnvTarget::SearchPath => None,
        }
    }
}

/// `EVY_DATA_DIR` wins. On Linux an absolute `$XDG_DATA_HOME` is the next choice: a relative value
/// is not a base directory under the XDG spec, so it is ignored. macOS never reads that variable.
/// Otherwise `$HOME` (or the packaged fallback) plus the path for `os`.
fn data_directory(os: Os, env: &Environment, home: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = env.path(EnvTarget::DataDir)? {
        return Ok(dir);
    }
    let data_home = match os {
        Os::Linux => env
            .system_path(EnvTarget::DataHome)
            .filter(|dir| dir.is_absolute()),
        Os::Macos => None,
    };
    if let Some(data_home) = data_home {
        return Ok(data_home.join(&HOST.data_dir.relative_to_data_home));
    }
    let base = match home {
        Some(dir) => dir.to_path_buf(),
        None => PathBuf::from(&HOST.data_dir.home_fallback),
    };
    Ok(base.join(HOST.data_dir.relative_to_home.get(os)))
}

/// `executable` in each install directory, in order.
fn installed<'a>(
    dirs: &'a [defaults::InstallDir],
    executable: &'a str,
) -> impl Iterator<Item = PathBuf> + 'a {
    dirs.iter()
        .map(move |dir| Path::new(HOST.install_dirs.path(*dir)).join(executable))
}

/// The model manager's timings.
fn model_timing(t: &Timing) -> ModelTiming {
    ModelTiming {
        request_timeout: t.request_timeout,
        connect_timeout: t.connect_timeout,
        pull_idle_timeout: t.long_operation_timeout,
        start_poll: t.poll,
        poll_interval: t.background_refresh,
        start_timeout: t.command_timeout,
    }
}

/// The tool server's limits and waits.
fn tool_settings(o: &Operational) -> ToolSettings {
    ToolSettings {
        limits: o.limits.tools,
        body_wait: o.timing.bounded_wait,
        tool_wait: o.timing.operation_timeout,
        prepare_wait: o.timing.approval_timeout.saturating_add(o.timing.grace),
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
        self.root.join(&HOST.layout.lock)
    }

    pub fn secret_key(&self) -> PathBuf {
        self.root.join(&HOST.layout.secret_key)
    }

    pub fn db(&self) -> PathBuf {
        self.root.join(&HOST.layout.db)
    }

    pub fn sync_addr(&self) -> PathBuf {
        self.root.join(&HOST.layout.sync_addr)
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join(&HOST.layout.logs)
    }

    pub fn host_log(&self) -> PathBuf {
        self.logs_dir().join(&HOST.layout.host_log)
    }

    pub fn ollama_log(&self) -> PathBuf {
        self.logs_dir().join(&HOST.layout.ollama_log)
    }

    /// `runtimes/<kind>/`.
    pub fn runtime_dir(&self, kind: RuntimeKind) -> PathBuf {
        self.root.join(&HOST.layout.runtimes).join(kind.as_str())
    }

    /// Mounted at `/home/node/.pi`; Pi's config lives in `agent/` below it.
    pub fn pi_home(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi).join(&HOST.layout.pi_home)
    }

    pub fn pi_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Pi)
            .join(&HOST.layout.workspace)
    }

    /// Mounted at `/data`; the `evy` profile lives in `profiles/evy/`.
    pub fn hermes_data(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes)
            .join(&HOST.layout.hermes_data)
    }

    pub fn hermes_workspace(&self) -> PathBuf {
        self.runtime_dir(RuntimeKind::Hermes)
            .join(&HOST.layout.workspace)
    }

    /// The directories mounted into a runtime container. Nothing private to the host may live
    /// in or above one of them.
    pub fn runtime_mounts(&self) -> [PathBuf; 4] {
        [
            self.pi_home(),
            self.pi_workspace(),
            self.hermes_data(),
            self.hermes_workspace(),
        ]
    }

    /// `permissions/`: the permission store with SQLite's side files. Only the owner may enter
    /// it, and it is outside every runtime mount, chat storage and sync.
    pub fn permissions_dir(&self) -> PathBuf {
        self.root.join(&HOST.layout.permissions)
    }

    /// `permissions/permissions.sqlite3`: grants, operation records and audit history.
    pub fn permissions_db(&self) -> PathBuf {
        self.permissions_dir().join(&HOST.layout.permissions_db)
    }

    /// `policies/`: the staged runtime gates, one digest-named directory per gate version. Never
    /// mounted as a whole: a launch mounts only its own gate's directory, read-only.
    pub fn policies_dir(&self) -> PathBuf {
        self.root.join(&HOST.layout.policies)
    }

    /// Create the root, `logs/`, every runtime mount directory and the owner-only permission
    /// directory.
    pub fn create_dirs(&self) -> Result<()> {
        let mounts = self.runtime_mounts();
        for dir in [self.root.clone(), self.logs_dir()].iter().chain(&mounts) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        create_private_dir(&self.permissions_dir())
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

/// Create a directory only the owner may enter, or tighten one that already exists.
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
    let bytes = HEXLOWER_PERMISSIVE
        .decode(text.trim().as_bytes())
        .with_context(|| format!("{} is not hex", path.display()))?;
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

/// First 8 chars of a host ID (container names, log prefixes).
pub fn short_id(host_id: &str) -> &str {
    host_id.get(..8).unwrap_or(host_id)
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;

    /// `config/fixtures/host/config.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        layout: LayoutCase,
        secret_key: SecretKeyCase,
        peer_addrs: PeerAddrs,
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
        /// Directory under a temporary dir that `create_dirs` builds.
        created_root: String,
        /// Octal permission bits of the permission directory, and of one left too open by an
        /// earlier run.
        private_dir_mode: String,
        loose_dir_mode: String,
    }

    /// Expected paths for `data_dir`.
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

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PeerAddrs {
        valid: ValidPeerAddr,
        invalid: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ValidPeerAddr {
        input: String,
        id: String,
        addr: SocketAddr,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/config.json")).unwrap()
    });

    /// The `settings` section of `config/fixtures/host/classifier.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ClassifierCases {
        valid: serde_json::Value,
        rejected: Vec<ClassifierCase>,
        malformed: Vec<ClassifierCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ClassifierCase {
        why: String,
        set: serde_json::Map<String, serde_json::Value>,
    }

    impl ClassifierCases {
        fn merged(&self, case: &ClassifierCase) -> serde_json::Value {
            let mut value = self.valid.clone();
            for (key, v) in &case.set {
                value[key] = v.clone();
            }
            value
        }
    }

    #[test]
    fn classifier_settings_are_validated() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../config/fixtures/host/classifier.json"
        ))
        .unwrap();
        let cases: ClassifierCases = serde_json::from_value(fixture["settings"].clone()).unwrap();
        let defaults = Settings::defaults();
        assert_eq!(defaults.classifier().mode, ClassifierMode::Off);

        let valid: ClassifierSettings = serde_json::from_value(cases.valid.clone()).unwrap();
        let mut accepted = defaults.clone();
        accepted.classifier = valid.clone();
        accepted.validate().unwrap();
        assert_eq!(accepted.classifier(), &valid);
        let data_dir = Path::new(&FX.layout.data_dir);
        assert_eq!(valid.bundle_dir(data_dir), data_dir.join(&valid.bundle));
        assert_eq!(valid.library_path(data_dir), data_dir.join(&valid.library));

        for case in &cases.rejected {
            let settings: ClassifierSettings =
                serde_json::from_value(cases.merged(case)).expect(&case.why);
            assert!(settings.validate().is_err(), "{}", case.why);
            let mut replaced = defaults.clone();
            replaced.classifier = settings;
            assert!(replaced.validate().is_err(), "{}", case.why);
        }
        for case in &cases.malformed {
            let parsed = serde_json::from_value::<ClassifierSettings>(cases.merged(case));
            assert!(parsed.is_err(), "{}", case.why);
        }
    }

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
            HostConfig::new(case.host_name.as_str(), &case.data_dir).layout(),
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

    /// The permission store's directory is the owner's alone, stays that way when an earlier
    /// run left it open, and no runtime container can see it.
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
        for mount in l.runtime_mounts() {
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
            // Every permission bit (`rwx` for user, group and others).
            assert_eq!(mode & 0o777, u32::from_str_radix(&case.mode, 8).unwrap());
        }

        let id = host_id(&loaded);
        assert_eq!(id.len(), case.hex_chars);
        assert_eq!(id, created.public().to_string());
        assert_eq!(id.parse::<iroh::EndpointId>().unwrap(), created.public());
        assert_eq!(short_id(&id), &id[..case.short_id_chars]);
    }

    /// Hosts and `--print-id` racing on a first launch all get the same complete key, and no
    /// temporary file is left behind. A temporary file left by an interrupted launch is ignored.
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

    /// A leftover `.secret.key.*.tmp` from a crashed launch is not the key, and does not
    /// stop a new one from being created.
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

    #[test]
    fn peer_addr_parsing() {
        let valid = &FX.peer_addrs.valid;
        let (id, addr) = parse_peer_addr(&valid.input).unwrap();
        assert_eq!(id, valid.id);
        assert_eq!(addr, valid.addr);
        for bad in &FX.peer_addrs.invalid {
            assert!(parse_peer_addr(bad).is_err(), "{bad:?}");
        }
    }
}
