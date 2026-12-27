//! Pi adapter: the Pi and the pi-acp found on this computer, or installed there (see
//! `programs.rs`). pi-acp is a child process, one per ACP connection.
//!
//! pi-acp starts a `pi` per session, through EVY's launcher (`runtimes/pi/start-pi.sh`, its
//! `PI_ACP_PI_COMMAND`): Pi and so its commands and file tools have the owner's `HOME` and `PATH`,
//! while `PI_CODING_AGENT_DIR` keeps Pi's settings, sessions and sign-ins in EVY's data folder.
//! Every tool call goes through EVY's hook, `runtimes/pi/evy-hook.ts` (see [`native_tools`]). The
//! owner's edits of the profile there are kept.
//!
//! To stop a turn, send `session/cancel` and wait for `stopReason: "cancelled"` before closing
//! stdin: closing it mid-turn leaves an unanswered user message in Pi's file.

mod extension;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::{PI_SESSION, embedded, fill};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::acp::AcpConnection;
use crate::config::claude::CLAUDE;
use crate::config::{AcpSettings, DataLayout, HostConfig, ModelSettings, PiLifecycle};
use crate::deps::InstallHolds;
use crate::deps::environment::HostEnvironment;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::deps::toolset::Programs;
use crate::disk::{path_text, write_atomic};
use crate::fresh::now_ms;
use crate::log::LogSink;
use crate::runtime::browser::{BrowserTools, LaunchGroups, NativeLaunch, ServerInstall};
use crate::runtime::endpoints::{HookEndpoint, LaunchEndpoints, ToolEndpoint};
use crate::runtime::features::FoundFeatures;
use crate::runtime::marks::{CommandMark, MarkPlace};
use crate::runtime::process::{self, LaunchSpec, StartedGroup};
use crate::runtime::profile_files::{FileRules, Format, ProfileFile, ProfileSet, read_tree};
use crate::runtime::programs::{NODE, ToolPrograms};
use crate::runtime::{
    HistoryTurn, ProgramsChanged, PutBack, RuntimeAdapter, RuntimeDescription, StartedRuntime,
    native_tools, pi_session, profiles, valid_session_id,
};
use extension::Extension;

const LAUNCH_JSON: &str = include_str!("../../../../config/runtimes/pi/launch.json");

/// Pi and its adapter, by their names in `config/dependencies.json`.
const PI: &str = "pi";
const PI_ACP: &str = "pi-acp";

/// `config/runtimes/pi/launch.json`. Its templates name the programs found, `{pi}` and `{pi_acp}`, the
/// folder of the Node.js found, `{node_bin}`, `{home}` (pi-acp's `HOME`), `{agent}` (Pi's agent
/// directory), `{launcher}` (what pi-acp runs as Pi), `{direct_tools}` (see
/// [`profiles::direct_tools`]), `{owner_home}` and `{owner_path}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PiLaunch {
    program: String,
    /// In front of the search path.
    path: Vec<String>,
    env: BTreeMap<String, String>,
    /// In `runtimes/pi/`: EVY's launcher, written at every launch.
    launcher: String,
    /// In `runtimes/pi/`: the data folder in which Pi's own launcher looks for a Node.js.
    data_home: String,
    /// Below it: where that is.
    node: String,
    /// Below the agent's `sessions/`: imported sessions.
    import_dir: String,
    /// In `runtimes/pi/`: the running pi-acp, for cleanup after a crash.
    record: String,
}

/// What one start runs, and what the engine learns of it.
struct Launch {
    spec: LaunchSpec,
    browser: BrowserTools,
    model: ModelBinding,
}

static LAUNCH: LazyLock<PiLaunch> =
    LazyLock::new(|| embedded("config/runtimes/pi/launch.json", LAUNCH_JSON));

/// `session/load` finds any `*.jsonl` under `agent/sessions/` by the id in its header and replays
/// history as message chunks.
#[expect(
    missing_debug_implementations,
    reason = "holds the owner's environment, which must not be printed"
)]
pub struct PiAdapter {
    layout: DataLayout,
    model: RwLock<ModelSettings>,
    lifecycle: PiLifecycle,
    acp: AcpSettings,
    programs: ToolPrograms,
    features: FoundFeatures,
    native: NativeLaunch,
    /// The sink handed to the last `start` or `cleanup`, for `discard_session` and `stop` log
    /// lines.
    log: Mutex<LogSink>,
    group: Mutex<Option<u32>>,
    /// The model of the profile the last launch left on disk. Held while the profile is read and
    /// written.
    profile: Mutex<Option<profiles::PiModel>>,
}

impl PiAdapter {
    /// Never fails: a missing or broken install shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig) -> Self {
        Self::for_owner(config, HostEnvironment::from_process())
    }

    pub fn for_owner(config: &HostConfig, host: HostEnvironment) -> Self {
        let layout = config.layout();
        let holds = InstallHolds::default();
        PiAdapter {
            programs: ToolPrograms::new(PI_ACP, config, host.clone(), holds.clone()),
            features: FoundFeatures::new(RuntimeKind::Pi),
            native: NativeLaunch::new(RuntimeKind::Pi, config, host, holds),
            layout,
            model: RwLock::new(config.settings.model().clone()),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.pi().clone(),
            log: Mutex::new(LogSink::discard()),
            group: Mutex::new(None),
            profile: Mutex::new(None),
        }
    }

    /// EVY's model, which a new profile names.
    fn model(&self) -> ModelSettings {
        (self.model.read())
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn launch_from(
        &self,
        programs: &Programs,
        endpoints: &LaunchEndpoints,
        groups: &LaunchGroups,
    ) -> Result<Launch> {
        let owner_path = self.owner_path()?;
        let mark = (self.command_marks().create()).context("preparing EVY's command prefix")?;
        let command_prefix = super::commands::prefix(&owner_path, &mark);
        let model = self.write_config(groups, endpoints.tools.as_ref(), Some(&command_prefix))?;
        native_tools::write_pi_launcher(
            &self.launcher_path(),
            &self.data_home().join(&LAUNCH.node),
        )?;
        let servers = self.agent_dir().join(&PI_SESSION.layout.mcp);
        let servers = read_tree(&servers, Format::Json)?.context("Pi has no MCP servers")?;
        let direct_tools = profiles::direct_tools(&servers);
        let launched = Some((&endpoints.hook, &mark, direct_tools.as_str()));
        Ok(Launch {
            spec: self.spec(programs, &owner_path, launched)?,
            browser: groups.browser.clone(),
            model,
        })
    }

    fn owner_path(&self) -> Result<String> {
        native_tools::owner_path(self.programs.owner())
            .context("the owner's search path is not known")
    }

    /// pi-acp's command and environment; `launch` is `None` only to describe it.
    ///
    /// The environment is the allow-list, what leads Claude Code to its login when I chose Claude, and that of
    /// `config/runtimes/pi/launch.json`: nothing from the owner's own Node or Pi setup (`~/.pi`,
    /// `~/.npm`, `NODE_OPTIONS`, `PI_*`) reaches it. `HOME` is `<pi-home>`, where pi-acp keeps its
    /// session map (`$HOME/.pi/pi-acp/`). `NPM_CONFIG_OFFLINE` and `NODE_ENV` are for pi-acp only:
    /// the launcher takes them out before Pi starts. Pi inherits the hook's address and token,
    /// which the hook takes out as it loads.
    fn spec(
        &self,
        programs: &Programs,
        owner_path: &str,
        launch: Option<(&HookEndpoint, &CommandMark, &str)>,
    ) -> Result<LaunchSpec> {
        let home = self.layout.pi_home();
        let agent = self.agent_dir();
        let launcher = self.launcher_path();
        let data_home = self.data_home();
        let owner_home = (self.file_home()).context("the owner's home folder is not known")?;
        let values = [
            ("pi_acp", path_text(&programs.get(PI_ACP)?.program)?),
            ("pi", path_text(&programs.get(PI)?.program)?),
            ("node_bin", path_text(programs.folder(NODE)?)?),
            ("home", path_text(&home)?),
            ("agent", path_text(&agent)?),
            ("launcher", path_text(&launcher)?),
            ("data_home", path_text(&data_home)?),
            ("direct_tools", launch.map_or("", |(_, _, tools)| tools)),
            ("owner_home", path_text(&owner_home)?),
            ("owner_path", owner_path),
        ];
        let path: Vec<PathBuf> = (LAUNCH.path.iter())
            .map(|folder| fill(folder, &values).into())
            .collect();
        let set: Vec<(String, String)> = (LAUNCH.env.iter())
            .map(|(name, value)| (name.clone(), fill(value, &values)))
            .collect();
        let claude = profiles::chats_with_claude(&self.model());
        let pass: &[String] = if claude { &CLAUDE.pi.pass } else { &[] };
        let mut env = self.programs.owner().child(pass, &path, &set)?;
        env.extend(HookEndpoint::launch_env(launch.map(|(hook, ..)| hook)));
        env.extend(launch.map(|(_, mark, _)| ((&mark.variable).into(), (&mark.value).into())));
        Ok(LaunchSpec {
            program: fill(&LAUNCH.program, &values).into(),
            args: Vec::new(),
            cwd: self.workspace(),
            env,
        })
    }

    /// `<pi-home>/agent` (Pi's `PI_CODING_AGENT_DIR`).
    pub fn agent_dir(&self) -> PathBuf {
        self.layout.pi_home().join(&PI_SESSION.layout.agent_dir)
    }

    fn workspace(&self) -> PathBuf {
        self.layout.pi_workspace()
    }

    fn record_path(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Pi)
            .join(&LAUNCH.record)
    }

    fn launcher_path(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Pi)
            .join(&LAUNCH.launcher)
    }

    fn data_home(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Pi)
            .join(&LAUNCH.data_home)
    }

    /// What Pi chats with Claude through, when I chose Claude for the chat.
    fn bridge(&self) -> Option<Extension> {
        self.bridge_for(&self.model())
    }

    /// What Pi chats with `model` through.
    fn bridge_for(&self, model: &ModelSettings) -> Option<Extension> {
        let folder = self.layout.runtime_dir(RuntimeKind::Pi);
        profiles::chats_with_claude(model).then(|| Extension::claude_bridge(&folder))
    }

    /// What Pi reaches every MCP server through.
    fn mcp_adapter(&self) -> Extension {
        Extension::mcp_adapter(&self.layout.runtime_dir(RuntimeKind::Pi))
    }

    /// The extensions this Pi needs besides EVY's hook.
    fn extensions(&self) -> impl Iterator<Item = Extension> + use<> {
        [self.mcp_adapter()].into_iter().chain(self.bridge())
    }

    fn command_marks(&self) -> MarkPlace {
        native_tools::command_marks(&self.layout, RuntimeKind::Pi)
    }

    /// Ends the recorded pi-acp (one a crashed host left running), then what the commands of
    /// the last launch left running (a server started with `&`), each within the stop wait.
    async fn end_recorded(&self) -> Result<process::LeftRunning> {
        process::end_recorded(
            &self.record_path(),
            self.lifecycle.stop_wait,
            self.lifecycle.exec_settle,
            self.lifecycle.stop_poll,
        )
        .await?;
        self.command_marks()
            .end_logged(
                self.lifecycle.stop_wait,
                self.lifecycle.stop_poll,
                &self.log(),
                RuntimeKind::Pi.as_str(),
            )
            .await
    }

    /// Finds the files of a session to discard: the imported file, or else the native file whose
    /// header names it. An id no import could have used finds nothing (`None`).
    fn session_lookup(&self, session_id: &str) -> Option<impl FnOnce() -> Vec<PathBuf> + use<>> {
        if !valid_session_id(session_id, self.lifecycle.session_id_bytes) {
            return None;
        }
        let sessions = self.agent_dir().join(&PI_SESSION.layout.sessions_dir);
        let import = self.import_path(session_id);
        let id = session_id.to_owned();
        Some(move || {
            let mut files = Vec::new();
            if import.exists() {
                files.push(import);
            } else {
                // A native session (from `session/new`) lives in Pi's own layout.
                find_session_files(&sessions, &id, &mut files);
            }
            files
        })
    }

    pub fn import_path(&self, session_id: &str) -> PathBuf {
        self.agent_dir()
            .join(&PI_SESSION.layout.sessions_dir)
            .join(&LAUNCH.import_dir)
            .join(format!("{session_id}.{}", PI_SESSION.layout.extension))
    }

    fn log(&self) -> LogSink {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Writes EVY's hook, on a Mac the tools of the Notes app, and what EVY owns of Pi's profile
    /// ([`ProfileSet`]). In `settings.json`, `!skills/**` keeps the owner's `~/.agents/skills` out,
    /// `!extensions/**` keeps Pi from loading what is in its own extensions folder, `-builtin:mcp`
    /// turns off the MCP client that is part of Pi, and `defaultTools` turns on the built-in tools of
    /// the enabled groups; an extension or a tool the owner named there stays. `mcp-adapter.json`
    /// supplies EVY's tools and the browser's server to `pi-mcp-adapter`. In a new profile,
    /// `samplingParams.reasoning_effort: "none"` turns thinking off, and the provider needs a
    /// placeholder `apiKey`.
    ///
    /// Returns the model the profile names.
    fn write_config(
        &self,
        launch: &LaunchGroups,
        tools: Option<&ToolEndpoint>,
        command_prefix: Option<&str>,
    ) -> Result<ModelBinding> {
        let mut written = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        let agent = self.agent_dir();
        create_folder(&self.workspace())?;
        let extensions: Vec<PathBuf> = (self.extensions().map(|extension| extension.path()))
            .chain([native_tools::write_pi_hook(&self.layout)?])
            .chain(native_tools::write_pi_notes(&self.layout, launch.os)?)
            .collect();
        let profile =
            profiles::render_pi(&self.model(), tools, launch, &extensions, command_prefix)?;
        let (names, rules) = (&PI_SESSION.layout, &profiles::PROFILE_RULES.pi);
        let file = |name: &str, rules, evys| ProfileFile {
            path: agent.join(name),
            rules,
            evys,
        };
        let bridge_settings = self.bridge().map(|_| {
            let settings = profiles::PI_CLAUDE_BRIDGE_JSON.to_owned();
            file(&CLAUDE.pi.bridge_settings, &rules.claude_bridge, settings)
        });
        // Nothing reads it now, and an earlier EVY left its servers and a token there.
        let builtin_mcp = file(&names.builtin_mcp, &rules.builtin_mcp, "{}".to_owned());
        let builtin_mcp = builtin_mcp.path.exists().then_some(builtin_mcp);
        // Pi's ACP adapter ignores `mcpServers` on session requests, so EVY's endpoint
        // goes in Pi's own profile.
        let set = ProfileSet {
            agent: RuntimeKind::Pi.display_name(),
            files: [
                file(&names.models, &rules.models, profile.models_json),
                file(&names.settings, &rules.settings, profile.settings_json),
                file(&names.mcp, &rules.mcp, profile.mcp_json),
                file(
                    &names.system_prompt,
                    &rules.system_prompt,
                    profile.system_md.to_owned(),
                ),
            ]
            .into_iter()
            .chain(bridge_settings)
            .chain(builtin_mcp)
            .collect(),
        };
        let model = settle(&self.model(), &set)?;
        // Only in a folder the set accepted: one that is a link may lead to the owner's own profile.
        let sessions = agent.join(&PI_SESSION.layout.sessions_dir);
        create_folder(&sessions.join(&LAUNCH.import_dir))?;
        *written = Some(model.clone());
        Ok(model.binding)
    }

    async fn end_group(&self) {
        let group = self
            .group
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(group) = group
            && !process::stop_group(group, self.lifecycle.stop_wait, self.lifecycle.stop_poll).await
        {
            self.log().warn(
                RuntimeKind::Pi.as_str(),
                format!(
                    "pi-acp did not stop within {:?}; it was killed",
                    self.lifecycle.stop_wait
                ),
            );
        }
    }
}

fn create_folder(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}

fn find_session_files(dir: &Path, session_id: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            find_session_files(&path, session_id, out);
        } else if path
            .extension()
            .is_some_and(|e| *e == *PI_SESSION.layout.extension)
            && entry.file_name().to_string_lossy().contains(session_id)
            && header_id(&path).as_deref() == Some(session_id)
        {
            out.push(path);
        }
    }
}

fn header_id(path: &Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(file).read_line(&mut first).ok()?;
    let v: Value = serde_json::from_str(first.trim()).ok()?;
    (v["type"] == PI_SESSION.entry_types.header.as_str())
        .then(|| v["id"].as_str().map(str::to_owned))
        .flatten()
}

/// Writes the files of `set`, of which the first is `models.json` and the second `settings.json`, for
/// an agent that is to chat with `model`.
fn settle(model: &ModelSettings, set: &ProfileSet<'_>) -> Result<profiles::PiModel> {
    let claude = profiles::chats_with_claude(model);
    let [models, settings] = [0, 1].map(|file| set.files[file].path.as_path());
    set.settle(|trees| {
        profiles::check_pi_profile(claude, (models, &trees[0]), (settings, &trees[1]))
    })
}

#[async_trait]
impl RuntimeAdapter for PiAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Pi
    }

    fn file_home(&self) -> Option<PathBuf> {
        // The launcher gives Pi this `HOME`, and Pi expands `~` with it.
        native_tools::owner_home(self.programs.owner())
    }

    fn check_settings(&self) -> Result<()> {
        profiles::check_pi_settings(&self.model())
    }

    fn describe(&self) -> RuntimeDescription {
        let found = self.programs.found();
        // What the next start runs, from what was found (nothing is looked for or written).
        let command = (self.owner_path())
            .and_then(|owner_path| self.spec(&found, &owner_path, None))
            .map_or_default(|spec| spec.describe());
        let (install, versions) = self.programs.described(&found);
        RuntimeDescription {
            kind: RuntimeKind::Pi,
            install,
            command,
            session_cwd: self.workspace().display().to_string(),
            versions,
            features: self.features.get(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking the Pi install…");
        self.features.forget();
        let programs = self.programs.ensure(progress).await?;
        self.features.read(programs.get(PI_ACP)?)?;
        let groups = self.native.ensure(progress).await?;
        for extension in self.extensions() {
            (extension.ensure(programs.folder(NODE)?, &self.programs, progress)).await?;
        }
        progress.report("writing Pi settings…");
        self.write_config(&groups, Some(&ToolEndpoint::unissued()), None)
            .map(drop)
    }

    fn use_model(&self, model: &ModelSettings) {
        *(self.model.write()).unwrap_or_else(PoisonError::into_inner) = model.clone();
    }

    fn named_model(&self) -> Result<Option<ModelBinding>> {
        let names = &PI_SESSION.layout;
        let [models, settings] =
            [&names.models, &names.settings].map(|name| self.agent_dir().join(name));
        let trees = read_tree(&models, Format::Json)?.zip(read_tree(&settings, Format::Json)?);
        let claude = profiles::chats_with_claude(&self.model());
        let model =
            trees.map(|(m, s)| profiles::check_pi_profile(claude, (&models, &m), (&settings, &s)));
        Ok(model.transpose()?.map(|model| model.binding))
    }

    fn write_model(&self, model: &ModelSettings) -> Result<PutBack> {
        let _writing = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        let (names, rules) = (&PI_SESSION.layout, &profiles::PROFILE_RULES.pi);
        let [models, settings] = [&rules.models, &rules.settings].map(FileRules::of_a_model_change);
        let file = |name: &str, rules, evys: &Value| -> Result<_> {
            Ok(ProfileFile {
                path: self.agent_dir().join(name),
                rules,
                evys: serde_json::to_string_pretty(evys)?,
            })
        };
        let set = ProfileSet {
            agent: RuntimeKind::Pi.display_name(),
            files: vec![
                file(&names.models, &models, &profiles::pi_models(model))?,
                file(&names.settings, &settings, &profiles::pi_settings(model))?,
            ],
        };
        if !set.files.iter().any(|file| file.path.exists()) {
            return Ok(Box::new(|| Ok(())));
        }
        set.undoable(|| settle(model, &set).map(drop))
    }

    fn use_google(&self, connected: bool) {
        self.native.use_google(connected);
    }

    fn write_google(&self, connected: bool) -> Result<()> {
        self.use_google(connected);
        let _writing = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        let path = self.agent_dir().join(&PI_SESSION.layout.mcp);
        if !path.exists() {
            return Ok(());
        }
        let rules = (profiles::PROFILE_RULES.pi.mcp).of_entries(&profiles::google::PI_NAMES);
        let servers = if connected {
            profiles::google::pi_servers(&ToolEndpoint::unissued())
        } else {
            Map::new()
        };
        let set = ProfileSet {
            agent: RuntimeKind::Pi.display_name(),
            files: vec![ProfileFile {
                path,
                rules: &rules,
                evys: json!({"mcpServers": servers}).to_string(),
            }],
        };
        set.settle(|_| Ok(()))
    }

    /// It reaches Claude through the bridge, on the login of Claude Code, which has a check of its own.
    async fn ensure_reach(&self, model: &ModelSettings, progress: &ProgressSink) -> Result<()> {
        let Some(bridge) = self.bridge_for(model) else {
            return Ok(());
        };
        let programs = self.programs.ensure(progress).await?;
        (bridge.ensure(programs.folder(NODE)?, &self.programs, progress)).await
    }

    fn install_holds(&self) -> InstallHolds {
        self.programs.holds().clone()
    }

    fn programs(&self) -> Vec<Resolved> {
        let (own, browser) = (self.programs.found(), self.native.programs());
        own.all().iter().chain(browser.all()).cloned().collect()
    }

    fn browser_install(&self) -> Option<ServerInstall> {
        self.native.install()
    }

    async fn condemn_install(&self) -> Result<()> {
        self.programs.condemn().await
    }

    async fn start(&self, log: LogSink, endpoints: LaunchEndpoints) -> Result<StartedRuntime> {
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log.clone();
        // A pi-acp an earlier start (or a crashed host) left running.
        self.stop().await?;
        let programs = self.programs.for_start().await?;
        let features = self.features.read(programs.get(PI_ACP)?)?;
        let groups = self.native.for_start().await?;
        for extension in self.extensions() {
            ensure!(extension.is_installed()?, ProgramsChanged);
        }
        // `prepare` has no command prefix, and the owner may have edited the profile since.
        let launch = self.launch_from(&programs, &endpoints, &groups)?;
        log.info(
            RuntimeKind::Pi.as_str(),
            format!("starting {}", launch.spec.describe()),
        );
        let agent = AcpConnection::launch(launch.spec.command(), log.clone(), &self.acp)
            .context("starting Pi")?;
        let group = agent.pid().context("pi-acp exited at once")?;
        *self.group.lock().unwrap_or_else(PoisonError::into_inner) = Some(group);
        let started = StartedGroup {
            kind: RuntimeKind::Pi,
            name: "pi-acp",
            group,
            marker: path_text(&programs.get(PI_ACP)?.program)?,
            record: &self.record_path(),
            log: &log,
        };
        let ready = started
            .finish(
                async { (agent.initialize(features).await).context("starting Pi") },
                self.stop(),
            )
            .await;
        let (conn, info) = ready?;
        Ok(StartedRuntime {
            conn,
            info,
            model: launch.model,
            browser: launch.browser,
        })
    }

    /// Writes `<pi-home>/agent/sessions/evy/<session_id>.jsonl`. Always a new file: Pi's
    /// `session/close` does not wait for its child, so an open session's file is never rewritten.
    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported session id {session_id:?}"
        );
        let path = self.import_path(session_id);
        let selected = (self.profile.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .context("no launch has read Pi's profile")?;
        let model = pi_session::SessionModel {
            provider: &selected.binding.provider,
            api: &selected.api,
            model: &selected.binding.model,
        };
        let workspace = self.workspace().display().to_string();
        let contents = pi_session::render(session_id, &workspace, model, turns, now_ms());
        tokio::task::spawn_blocking(move || {
            if path.exists() {
                bail!(
                    "{} already exists; every import needs a fresh session id",
                    path.display()
                );
            }
            write_atomic(&path, contents.as_bytes())
        })
        .await
        .context("import task panicked")?
    }

    /// Pi takes the next prompt whatever became of the turn before it.
    async fn give_up_lost_turn(&self, _session_id: &str) -> Result<()> {
        Ok(())
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        let log = self.log();
        super::close_session(RuntimeKind::Pi, self.features.get(), conn, session_id, &log).await;
        let Some(lookup) = self.session_lookup(session_id) else {
            return;
        };
        let removed = tokio::task::spawn_blocking(move || {
            lookup()
                .into_iter()
                .map(|f| std::fs::remove_file(&f).map(|()| f))
                .collect::<Vec<_>>()
        })
        .await;
        match removed {
            Ok(results) => {
                for r in results {
                    match r {
                        Ok(f) => log.debug(
                            RuntimeKind::Pi.as_str(),
                            format!("discarded {}", f.display()),
                        ),
                        Err(e) => log.warn(
                            RuntimeKind::Pi.as_str(),
                            format!("discarding {session_id}: {e}"),
                        ),
                    }
                }
            }
            Err(e) => log.warn(
                RuntimeKind::Pi.as_str(),
                format!("discarding {session_id}: {e}"),
            ),
        }
    }

    async fn stop(&self) -> Result<process::LeftRunning> {
        // The client has exited (or was killed); pi-acp normally exits with it.
        self.end_group().await;
        self.end_recorded().await
    }

    async fn cleanup(&self, log: LogSink) -> Result<process::LeftRunning> {
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log;
        self.end_recorded().await
    }
}

#[cfg(test)]
mod tests;
