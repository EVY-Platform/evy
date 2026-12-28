//! Host configuration. Where it keeps its files is in `data_dir`.
//!
//! [`Settings`] is the resolved, immutable configuration snapshot: packaged defaults from
//! `config/*.json` (`defaults`), overridden by the allowlisted environment variables
//! ([`environment`]), validated and derived into URLs ([`endpoints`]) once, at the application
//! boundary. [`HostConfig`] carries it; each component receives only the part it uses.

pub mod claude;
mod data_dir;
pub(crate) mod defaults;
pub mod endpoints;
pub mod environment;
pub(crate) mod google;
pub mod limits;
pub mod operational;
pub mod parts;
pub mod timing;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use claude::LayerModels;
use defaults::{ClassifierSettings, ENV, EnvTarget, HOST, MODEL};
use endpoints::{OllamaManagement, OllamaOrigin};
use evy_contracts::answers::{Layer, Source};
use evy_contracts::os::Os;
use evy_contracts::runtime_names::{BrowserTarget, RuntimeKind, ToolGroup};
use evy_contracts::wire_name;
use serde::Serialize;
use url::Url;

pub use data_dir::{DataLayout, HostLock, host_id, load_or_create_secret_key};
pub(crate) use data_dir::{InUse, create_private_dir};
pub use environment::Environment;
use environment::ProgramSettings;
pub use limits::Limits;
pub use operational::Component;
pub use operational::{
    AcpSettings, ApprovalSettings, EngineSettings, HermesLifecycle, HostRankSettings,
    InstallSettings, IntentSettings, Operational, PageSubjectSettings, PermissionSettings,
    PiLifecycle, SchedulerSettings, SteerSettings, StoreSettings, SyncSettings,
};
pub use timing::{ModelTiming, Timing};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    /// Display name (`--name`), shown in the window title and sent to peers.
    pub name: String,
    /// `--data-dir`, else `EVY_DATA_DIR`, else [`HostSettings::data_dir`].
    pub data_dir: PathBuf,
    /// Peer host IDs from `--peer` and `--peer-addr`. They are pinned: sync always allows them and
    /// the owner cannot remove them while this host runs.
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
    /// The browser the browser tools attach to. It has no default, so that nothing but the app
    /// itself reaches the owner's own.
    pub browser: BrowserTarget,
    /// The folder holding the pinned `CatBoost` library, when not the data folder's own
    /// (`classifier.library`). Tests share the one `scripts/fetch-classifier.sh` downloads.
    pub classifier_library: Option<PathBuf>,
    /// The program that scores each step, when not the one beside EVY's own (`classifier.program`). A
    /// test names the one Cargo built.
    pub classifier_program: Option<PathBuf>,
    /// The folder that stands for this computer when EVY looks for a program or installs one:
    /// `/Applications`, `/usr` and the home are inside it, and so are the system's own commands.
    /// `None` is the computer itself. A test gives a throwaway one, where nothing can be installed
    /// but what the test puts there.
    pub install_home: Option<PathBuf>,
}

impl HostConfig {
    pub fn new(
        name: impl Into<String>,
        data_dir: impl Into<PathBuf>,
        browser: BrowserTarget,
    ) -> Self {
        HostConfig {
            name: name.into(),
            data_dir: data_dir.into(),
            peers: Vec::new(),
            peer_addrs: BTreeMap::new(),
            runtime: None,
            no_relay: false,
            sync_bind: None,
            settings: Arc::new(Settings::defaults()),
            browser,
            classifier_library: None,
            classifier_program: None,
            install_home: None,
        }
    }

    #[must_use]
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
    programs: ProgramSettings,
    google_client: Option<PathBuf>,
    tools: ToolSettings,
    timing: Timing,
    views: operational::Views,
    classifier: ClassifierSettings,
    /// The native tool groups each runtime may use behind EVY's hook (`native_tools` in
    /// `config/host.json`, packaged with `files`, `shell` and `browser`).
    native_tools: BTreeMap<RuntimeKind, Vec<ToolGroup>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToolSettings {
    pub limits: limits::ToolLimits,
    pub body_wait: Duration,
    /// How long a call waits for the engine: an MCP tool call, and a hook's `attach` or
    /// `report`.
    pub tool_wait: Duration,
    /// How long EVY may read a file for a hook's call: the first look at a check's target and the
    /// second look before an allowed change commits.
    pub observe_wait: Duration,
    /// How long a hook's `check` may stay open for the decision. The owner may be answering a
    /// question, so it is the approval timeout plus its reply margin: the engine's own expiry
    /// always answers first, and each question is capped at the time left after that margin.
    pub check_wait: Duration,
    /// The margin the engine keeps between its own deadline and [`Self::check_wait`].
    pub reply_margin: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSettings {
    name: String,
    data_dir: Option<PathBuf>,
    default_runtime: RuntimeKind,
    tool_bind: SocketAddr,
}

/// Nothing says where EVY's data goes.
#[derive(Debug)]
pub(crate) struct NoHomeFolder;

impl std::fmt::Display for NoHomeFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no home folder, and neither EVY_DATA_DIR nor --data-dir names a data folder")
    }
}

impl std::error::Error for NoHomeFolder {}

impl HostSettings {
    /// The host name when `--name` is not given.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `EVY_DATA_DIR`, else on Linux an absolute `$XDG_DATA_HOME` plus the packaged suffix, else
    /// `$HOME` plus the path for this operating system. Fails when none of them is set: only
    /// `--data-dir` names a folder then.
    pub fn data_dir(&self) -> Result<&Path> {
        (self.data_dir.as_deref()).ok_or_else(|| NoHomeFolder.into())
    }

    /// The runtime used when neither `--runtime` nor a saved selection says otherwise.
    pub fn default_runtime(&self) -> RuntimeKind {
        self.default_runtime
    }

    /// Where the MCP tool server listens (loopback; port zero lets the OS pick).
    pub fn tool_bind(&self) -> SocketAddr {
        self.tool_bind
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSettings {
    base: String,
    /// EVY's own copy of `base`. `None` on another computer, where EVY makes none.
    copy: Option<String>,
    reasoning_effort: String,
    ollama: OllamaOrigin,
    runtime_base: Url,
    ollama_context: u64,
    pi_context: u64,
    hermes_minimum: u64,
    timing: ModelTiming,
    serve_args: Vec<String>,
    host_variable: String,
    use_proxy: bool,
    layers: LayerModels,
    set_by: SetBy,
}

/// The variables that name the address and the model. What a variable names, only it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize)]
pub struct SetBy {
    pub address: Option<&'static str>,
    pub model: Option<&'static str>,
}

/// The server at `address`, which a profile names with the path the agents call.
pub(crate) fn server_of(address: &str) -> &str {
    let address = address.trim_end_matches('/');
    address
        .strip_suffix(&MODEL.runtime_api_path)
        .unwrap_or(address)
}

/// EVY's default model: the one for this computer, then those for others.
pub(crate) fn default_models() -> impl Iterator<Item = &'static str> {
    let here = Os::current().ok();
    let others = Os::ALL.into_iter().filter(move |os| Some(*os) != here);
    (here.into_iter().chain(others)).map(|os| MODEL.model.ids.get(os).as_str())
}

impl ModelSettings {
    /// The model that EVY and its agents call.
    pub fn id(&self) -> &str {
        self.copy.as_deref().unwrap_or(&self.base)
    }

    /// The model of the settings, which EVY's copy is made from.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// EVY's copy of `base` on the server at `ollama`, as it is named when nothing else has the name.
    fn copy_at(ollama: &OllamaOrigin, base: &str) -> Option<String> {
        let copied = ollama.management() == OllamaManagement::Local;
        copied.then(|| format!("{}{base}", MODEL.model.copy_prefix))
    }

    /// The same settings, whose copy has this name. Without a copy they stay as they are.
    #[must_use]
    pub(crate) fn with_copy(mut self, name: &str) -> ModelSettings {
        if let Some(copy) = &mut self.copy {
            name.clone_into(copy);
        }
        self
    }

    /// The same settings with the model `base` of the server at `ollama`.
    #[must_use]
    pub(crate) fn with_pair(mut self, ollama: OllamaOrigin, base: String) -> ModelSettings {
        self.copy = ModelSettings::copy_at(&ollama, &base);
        self.runtime_base = endpoints::runtime_base(&ollama, &MODEL.runtime_api_path);
        self.ollama = ollama;
        self.base = base;
        self
    }

    pub fn set_by(&self) -> SetBy {
        self.set_by
    }

    /// The same settings, which call the model they name.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn without_copy(mut self) -> ModelSettings {
        self.copy = None;
        self
    }

    /// Display name: the model id, so a profile never shows one model under another's name.
    /// Presentation only: identities and history hashes never include it.
    pub fn label(&self) -> &str {
        self.id()
    }

    pub(crate) fn reasoning_effort(&self) -> &str {
        &self.reasoning_effort
    }

    pub fn ollama(&self) -> &OllamaOrigin {
        &self.ollama
    }

    /// The OpenAI-compatible base both runtime profiles use: the origin above, with the API path.
    pub fn runtime_base(&self) -> &Url {
        &self.runtime_base
    }

    /// Context of every call: EVY's copy has it, and Hermes is configured with it.
    pub fn ollama_context(&self) -> u64 {
        self.ollama_context
    }

    pub fn pi_context(&self) -> u64 {
        self.pi_context
    }

    /// The smallest context Hermes runs with.
    pub(crate) fn hermes_minimum(&self) -> u64 {
        self.hermes_minimum
    }

    pub(crate) fn timing(&self) -> ModelTiming {
        self.timing
    }

    pub(crate) fn serve_args(&self) -> &[String] {
        &self.serve_args
    }

    /// Child variable carrying the listen address to a spawned `ollama serve`.
    pub(crate) fn host_variable(&self) -> &str {
        &self.host_variable
    }

    pub(crate) fn use_proxy(&self) -> bool {
        self.use_proxy
    }

    /// The same settings, in which `layer` gets its answers from `source`.
    #[must_use]
    pub(crate) fn with_source(mut self, layer: Layer, source: Source) -> ModelSettings {
        self.layers = self.layers.with(layer, source);
        self
    }

    /// The same settings, in which every layer gets its answers from this model.
    #[must_use]
    pub(crate) fn all_local(mut self) -> ModelSettings {
        self.layers = self.layers.all_local();
        self
    }

    /// Where each layer gets its answers.
    pub fn layers(&self) -> &LayerModels {
        &self.layers
    }
}

impl Settings {
    pub fn defaults() -> Settings {
        Self::defaults_for(Os::current().expect("this operating system is supported"))
    }

    /// Packaged defaults for `os`, with no environment at all.
    ///
    /// Tests use this to assert every OS's expectations on either platform.
    pub fn defaults_for(os: Os) -> Settings {
        Self::resolve_for(os, &Environment::empty()).expect("packaged defaults are valid")
    }

    pub fn defaults_with(adjust: impl FnOnce(&mut Operational)) -> Result<Self> {
        Self::resolve_with(Os::current()?, &Environment::empty(), adjust)
    }

    /// Packaged defaults for this build's OS, overridden by `env`. Fails, naming the variable,
    /// on any override it cannot read, before anything is created. What only Pi or Hermes can
    /// refuse (context budgets, Hermes' timeouts) is checked by its adapter when it starts.
    pub fn resolve(env: &Environment) -> Result<Settings> {
        Self::resolve_for(Os::current()?, env)
    }

    pub fn resolve_for(os: Os, env: &Environment) -> Result<Settings> {
        Self::resolve_with(os, env, |_| {})
    }

    pub(crate) fn resolve_with(
        os: Os,
        env: &Environment,
        adjust: impl FnOnce(&mut Operational),
    ) -> Result<Self> {
        use environment::{model, tokens};
        environment::check_mapping()?;
        let mut operational = operational::PACKAGED.clone();
        adjust(&mut operational);
        operational.validate()?;
        let views = operational.views(os);

        let home = env.system_path(EnvTarget::Home);
        let data_dir = data_directory(os, env, home.as_deref())?;
        let layers = LayerModels::resolve(env, data_dir.as_deref(), cfg!(debug_assertions))?;
        let tool_bind = SocketAddr::new(HOST.loopback, HOST.tool_server.port);
        let host = HostSettings {
            name: HOST.name.clone(),
            data_dir,
            default_runtime: HOST.default_runtime,
            tool_bind,
        };

        let address = env.text(EnvTarget::OllamaUrl)?;
        let ollama = match &address {
            Some((n, v)) => endpoints::parse_ollama_origin(n, v)?,
            None => {
                endpoints::parse_ollama_origin("config/model.json ollama_url", &MODEL.ollama_url)?
            }
        };
        let runtime_base = endpoints::runtime_base(&ollama, &MODEL.runtime_api_path);
        let named = model(env, EnvTarget::Model)?;
        let set_by = SetBy {
            address: address.map(|(variable, _)| variable),
            model: (named.is_some()).then(|| environment::name(EnvTarget::Model)),
        };
        let base = named.unwrap_or_else(|| MODEL.model.ids.get(os).clone());
        let ollama_context =
            tokens(env, EnvTarget::OllamaContextLength)?.unwrap_or(MODEL.context.ollama_tokens);
        // Pi plans for the whole window Ollama serves unless told to use less.
        let pi_context = tokens(env, EnvTarget::PiContextLength)?.unwrap_or(ollama_context);
        let timing = operational.timing.model;
        let model = ModelSettings {
            copy: ModelSettings::copy_at(&ollama, &base),
            base,
            reasoning_effort: MODEL.model.reasoning_effort.clone(),
            ollama,
            runtime_base,
            ollama_context,
            pi_context,
            hermes_minimum: MODEL.context.hermes_minimum_tokens,
            timing,
            serve_args: MODEL.binary.serve_args.clone(),
            host_variable: MODEL.binary.host_variable.clone(),
            use_proxy: MODEL.use_proxy,
            layers,
            set_by,
        };

        let tools = tool_settings(&operational);
        defaults::DEV.validate()?;
        for target in [EnvTarget::DevASyncPort, EnvTarget::DevBSyncPort] {
            environment::port(env, target)?;
        }
        let settings = Settings {
            host,
            model,
            programs: ProgramSettings::resolve(env)?,
            google_client: env.path(EnvTarget::GoogleClient)?,
            tools,
            timing: operational.timing,
            views,
            classifier: HOST.classifier.clone(),
            native_tools: HOST.native_tools.clone(),
        };
        settings.validate()?;
        Ok(settings)
    }

    /// The settings EVY itself depends on. Each runtime's adapter checks its own at start.
    pub fn validate(&self) -> Result<()> {
        for kind in RuntimeKind::ALL {
            check_groups(kind, self.native_tools(kind))?;
        }
        if !self.host.tool_bind.ip().is_loopback() {
            bail!("the tool server must bind a loopback address");
        }
        self.classifier.validate()
    }

    pub fn host(&self) -> &HostSettings {
        &self.host
    }

    pub fn model(&self) -> &ModelSettings {
        &self.model
    }

    /// The same settings with another model to call.
    #[must_use]
    pub(crate) fn with_model(mut self, model: ModelSettings) -> Settings {
        self.model = model;
        self
    }

    /// The file of a Google client to use instead of EVY's own.
    pub(crate) fn google_client(&self) -> Option<&Path> {
        self.google_client.as_deref()
    }

    pub(crate) fn programs(&self) -> &ProgramSettings {
        &self.programs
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

    pub fn install(&self) -> &InstallSettings {
        &self.views.install
    }

    pub fn hermes(&self) -> &HermesLifecycle {
        &self.views.hermes
    }

    pub(crate) fn classifier(&self) -> &ClassifierSettings {
        &self.classifier
    }

    /// These settings with other limits for the program that scores each step, for tests: `start` until
    /// it is ready and `score` for one step.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_classifier_limits(mut self, start: Duration, score: Duration) -> Self {
        self.classifier.start_timeout = start;
        self.classifier.timeout = score;
        self
    }

    pub fn timing(&self) -> &Timing {
        &self.timing
    }

    pub(crate) fn native_tools(&self, kind: RuntimeKind) -> &[ToolGroup] {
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

    #[cfg(test)]
    pub(crate) fn without_runtime(mut self, kind: RuntimeKind) -> Settings {
        self.native_tools.remove(&kind);
        self
    }

    pub(crate) fn tools(&self) -> ToolSettings {
        self.tools
    }

    pub fn fixed_sync_bind(&self, port: u16) -> SocketAddr {
        SocketAddr::new(self.views.sync.fixed_port_bind, port)
    }

    /// The value `.env.example` shows for a variable (`None`: no packaged value).
    pub(crate) fn example_default(&self, target: EnvTarget) -> Option<String> {
        match target {
            EnvTarget::OllamaUrl => Some(self.model.ollama.base()),
            EnvTarget::Model => Some(self.model.base.clone()),
            EnvTarget::OllamaContextLength => Some(self.model.ollama_context.to_string()),
            EnvTarget::PiContextLength => Some(self.model.pi_context.to_string()),
            EnvTarget::DevASyncPort => defaults::DEV.port(0).map(|port| port.to_string()),
            EnvTarget::DevBSyncPort => defaults::DEV.port(1).map(|port| port.to_string()),
            EnvTarget::ChatModel | EnvTarget::PermissionsModel | EnvTarget::SteeringModel => {
                Some(Source::Local.as_str().to_owned())
            }
            EnvTarget::ClaudeModel => Some(self.model.layers.claude_model().to_owned()),
            EnvTarget::DataDir
            | EnvTarget::DataHome
            | EnvTarget::ClaudeBinary
            | EnvTarget::OllamaBinary
            | EnvTarget::PiBinary
            | EnvTarget::PiAcpBinary
            | EnvTarget::HermesBinary
            | EnvTarget::GoogleClient
            | EnvTarget::Home
            | EnvTarget::SearchPath => None,
        }
    }
}

/// `EVY_DATA_DIR` wins. On Linux an absolute `$XDG_DATA_HOME` is the next choice: a relative value
/// is not a base directory under the XDG spec, so it is ignored. macOS never reads that variable.
/// Otherwise `$HOME` plus the path for `os`, and no folder without `$HOME`.
fn data_directory(os: Os, env: &Environment, home: Option<&Path>) -> Result<Option<PathBuf>> {
    if let Some(dir) = env.path(EnvTarget::DataDir)? {
        return Ok(Some(dir));
    }
    let data_home = match os {
        Os::Linux => env
            .system_path(EnvTarget::DataHome)
            .filter(|dir| dir.is_absolute()),
        Os::Macos => None,
    };
    if let Some(data_home) = data_home {
        return Ok(Some(data_home.join(&HOST.data_dir.relative_to_data_home)));
    }
    Ok(home.map(|home| home.join(HOST.data_dir.relative_to_home.get(os))))
}

fn tool_settings(o: &Operational) -> ToolSettings {
    ToolSettings {
        limits: o.limits.tools,
        body_wait: o.timing.tools.body_wait,
        tool_wait: o.timing.tools.tool_wait,
        observe_wait: o.timing.tools.observe_wait,
        check_wait: (o.timing.approvals.timeout).saturating_add(o.timing.approvals.reply_margin),
        reply_margin: o.timing.approvals.reply_margin,
    }
}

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
fn check_groups(kind: RuntimeKind, groups: &[ToolGroup]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for group in groups {
        ensure!(
            seen.insert(group),
            "native_tools.{kind}: {group:?} is listed twice"
        );
    }
    ensure!(
        seen.contains(&ToolGroup::Browser),
        "config/host.json: native_tools.{kind} must list \"{}\"",
        wire_name(&ToolGroup::Browser)
    );
    Ok(())
}

/// `.env.example`: one commented line per variable with its packaged default, generated from
/// `config/env.json` and the resolved defaults (a test keeps the checked-in copy in step).
///
/// A default that is the same on every OS stays one line. A default that differs is one line per
/// OS, each after its own `os_labels` comment line, so the file can show both without naming an OS
/// in code and every assignment is valid shell once uncommented.
pub fn env_example() -> String {
    let resolved = Os::ALL.map(|os| (os, Settings::defaults_for(os)));
    let mut out = String::new();
    out.push_str(
        "# EVY environment overrides. Generated from config/env.json: do not edit by hand.\n\
         # EVY never loads this file. Export a variable in the shell that starts EVY, then restart.\n\
         # Unset a variable to return to the packaged default shown here.\n",
    );
    for v in &ENV.variables {
        out.push('\n');
        out.extend(["# ", v.summary.as_str(), "\n"]);
        let values: Vec<_> = resolved
            .iter()
            .map(|(os, settings)| (*os, settings.example_default(v.target)))
            .collect();
        let same = values.iter().all(|(_, value)| value == &values[0].1);
        let rows = if same {
            &values[..1]
        } else {
            values.as_slice()
        };
        for (os, value) in rows {
            if !same {
                out.extend(["# ", ENV.os_labels.get(*os).as_str(), ":\n"]);
            }
            out.extend([
                "# ",
                v.name.as_str(),
                "=",
                value.as_deref().unwrap_or(""),
                "\n",
            ]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        peer_addrs: PeerAddrs,
        /// Read by the `config::operational` tests.
        #[serde(rename = "operational")]
        _operational: serde::de::IgnoredAny,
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

        let valid: ClassifierSettings = serde_json::from_value(cases.valid.clone()).unwrap();
        let mut accepted = defaults.clone();
        accepted.classifier = valid.clone();
        accepted.validate().unwrap();
        assert_eq!(accepted.classifier(), &valid);
        let data_dir = Path::new("data");
        assert_eq!(valid.library_dir(data_dir), data_dir.join(&valid.library));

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
