//! Pi adapter: `@earendil-works/pi-coding-agent` + `pi-acp`, installed in EVY's data folder (see
//! [`install`]) and started as a child process, one per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | install the pinned Node, Pi, pi-acp and browser server if missing, and write EVY's hook and Pi's profile (EVY-managed, overwritten each start) |
//! | `start` | run pi-acp from the install in its own process group, with `HOME` at `<pi-home>` (pi-acp keeps its session map in `$HOME/.pi/pi-acp/`), and put it on record before it is asked anything. A start that fails leaves nothing running |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `runtime::files`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the session's file |
//! | `stop` | end the process group (pi-acp and the Pi it started), then every process a command left running (see [`MarkPlace`]) |
//! | `cleanup` | the same for a group a crashed host recorded, if it is still the one EVY started |
//!
//! The child's environment is the toolchain's allow-list plus the launch section of
//! `config/runtimes/pi/install.json`: nothing from the owner's own Node or Pi setup (`~/.pi`,
//! `~/.npm`, `NODE_OPTIONS`, `PI_*`) reaches it.
//!
//! pi-acp starts a `pi` per session, through EVY's launcher (`runtimes/pi/start-pi.sh`, its
//! `PI_ACP_PI_COMMAND`): Pi and so its commands and file tools have the owner's `HOME` and `PATH`,
//! while `PI_CODING_AGENT_DIR` keeps Pi's settings, sessions and sign-ins in EVY's data folder.
//! `!skills/**` in `settings.json` keeps the owner's `~/.agents/skills` out.
//!
//! Every tool call goes through EVY's hook, `runtimes/pi/evy-hook.ts` (see [`native_tools`]),
//! which `settings.json` names on every launch; `!extensions/**` there keeps Pi from loading
//! anything else from `agent/extensions/`.
//!
//! Facts: `NPM_CONFIG_OFFLINE=true` is set at launch; `defaultTools` turns on the built-in tools of
//! the enabled groups and no other; the managed `mcp.json` supplies EVY's tools and the browser's
//! server.
//! Pi inherits the hook's address and token from pi-acp; the hook takes them out as it loads.
//! `samplingParams.reasoning_effort: "none"` turns thinking off; the provider needs a placeholder
//! `apiKey`. Capabilities: `loadSession`,
//! `sessionCapabilities: {list, close, delete}`, no `session/resume`. `session/load` finds any
//! `*.jsonl` under `agent/sessions/` by the id in its header and replays history as message chunks.
//! Stop: `session/cancel` and wait for `stopReason: "cancelled"` before closing stdin (closing
//! stdin mid-turn leaves an unanswered user message in Pi's file).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use crate::acp::AcpConnection;
use crate::config::{AcpSettings, DataLayout, HostConfig, ModelSettings, PiLifecycle};
use crate::contracts::PI_SESSION;
use crate::log::LogSink;
use crate::record::now_ms;
use crate::runtime::browser::{FirstStep, LaunchGroups, NativeLaunch};
use crate::runtime::endpoints::{HookEndpoint, ToolEndpoint};
use crate::runtime::files::{path_text, write_atomic, write_atomic_private};
use crate::runtime::install::{self, Installed, Installer, ProgressSink};
use crate::runtime::marks::{CommandMark, MarkPlace};
use crate::runtime::native_tools::CommandEnvironment;
use crate::runtime::process::{self, LaunchSpec, StartedGroup};
use crate::runtime::{
    HistoryTurn, RuntimeAdapter, RuntimeDescription, StartedRuntime, native_tools, pi_session,
    profiles, valid_session_id,
};
use crate::runtime_names::RuntimeKind;

/// The `launch` section of `config/runtimes/pi/install.json`. Templates may name the install's
/// values, `{home}` (pi-acp's `HOME`), `{agent}` (Pi's agent directory), `{launcher}` (what pi-acp
/// runs as Pi), `{owner_home}` and `{owner_path}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PiLaunch {
    program: String,
    args: Vec<String>,
    /// In front of the search path.
    path: Vec<String>,
    env: BTreeMap<String, String>,
    /// In `runtimes/pi/`: EVY's launcher, written at every launch.
    launcher: String,
    /// Below the agent's `sessions/`: imported sessions.
    import_dir: String,
    /// In `runtimes/pi/`: the running pi-acp, for cleanup after a crash.
    record: String,
}

/// What one start runs, and what the engine learns of it.
struct Launch {
    spec: LaunchSpec,
    first_step: FirstStep,
}

static LAUNCH: LazyLock<PiLaunch> = LazyLock::new(|| {
    install::launch_section(install::recipe(RuntimeKind::Pi))
        .expect("packaged Pi launch section is valid")
});

#[expect(
    missing_debug_implementations,
    reason = "holds the tool endpoint's bearer token, which must not be printed"
)]
pub struct PiAdapter {
    layout: DataLayout,
    model: ModelSettings,
    lifecycle: PiLifecycle,
    acp: AcpSettings,
    installer: Installer,
    tools: Option<ToolEndpoint>,
    native: NativeLaunch,
    /// The sink handed to the last `start` or `cleanup`, for `discard_session` and `stop` log
    /// lines.
    log: Mutex<LogSink>,
    group: Mutex<Option<u32>>,
}

impl PiAdapter {
    /// Never fails: a missing or broken install shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig) -> Self {
        Self::for_owner(config, install::HostEnvironment::from_process())
    }

    pub fn for_owner(config: &HostConfig, host: install::HostEnvironment) -> Self {
        let layout = config.layout();
        PiAdapter {
            installer: Installer::new(layout.installs_dir(), &config.settings, host),
            layout,
            model: config.settings.model().clone(),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.pi().clone(),
            tools: None,
            native: NativeLaunch::new(RuntimeKind::Pi, config),
            log: Mutex::new(LogSink::discard()),
            group: Mutex::new(None),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    #[cfg(test)]
    fn with_installer(mut self, installer: Installer) -> Self {
        self.installer = installer;
        self
    }

    fn installed(&self) -> Result<Installed> {
        self.installer.locate(install::packaged(RuntimeKind::Pi)?)
    }

    fn launch_from(
        &self,
        installed: &Installed,
        hook: &HookEndpoint,
        groups: &LaunchGroups,
    ) -> Result<Launch> {
        let commands = (self.command_environment()).context("preparing EVY's command prefix")?;
        let command_prefix =
            super::commands::prefix(&commands).context("preparing EVY's command prefix")?;
        self.write_config(groups, Some(&command_prefix))?;
        native_tools::write_pi_launcher(&self.launcher_path())?;
        Ok(Launch {
            spec: self.spec(installed, Some((hook, &commands.mark)))?,
            first_step: groups.browser.first_step.clone(),
        })
    }

    /// What a command of one launch runs with, under a mark of its own.
    fn command_environment(&self) -> Result<CommandEnvironment> {
        let owner_path = self.owner_path()?;
        let mark = self.command_marks().create()?;
        Ok(CommandEnvironment::owner(owner_path, mark))
    }

    fn owner_path(&self) -> Result<String> {
        native_tools::owner_path(self.installer.host())
            .context("the owner's search path is not known")
    }

    /// pi-acp's command and environment; `launch` is `None` only to describe it.
    fn spec(
        &self,
        installed: &Installed,
        launch: Option<(&HookEndpoint, &CommandMark)>,
    ) -> Result<LaunchSpec> {
        let home = self.layout.pi_home();
        let agent = self.agent_dir();
        let launcher = self.launcher_path();
        let owner_home = (self.file_home()).context("the owner's home folder is not known")?;
        let owner_path = self.owner_path()?;
        let extra = [
            ("home", path_text(&home)?),
            ("agent", path_text(&agent)?),
            ("launcher", path_text(&launcher)?),
            ("owner_home", path_text(&owner_home)?),
            ("owner_path", &owner_path),
        ];
        let mut env = installed.environment(
            self.installer.host(),
            &[],
            &LAUNCH.path,
            &LAUNCH.env,
            &extra,
        )?;
        env.extend(HookEndpoint::launch_env(launch.map(|(hook, _)| hook)));
        env.extend(launch.map(|(_, mark)| ((&mark.variable).into(), (&mark.value).into())));
        Ok(LaunchSpec {
            program: installed.path(&LAUNCH.program, &extra)?,
            args: LAUNCH
                .args
                .iter()
                .map(|a| installed.fill(a, &extra))
                .collect::<Result<_>>()?,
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn write_config(&self, launch: &LaunchGroups, command_prefix: Option<&str>) -> Result<()> {
        let agent = self.agent_dir();
        for dir in [
            agent
                .join(&PI_SESSION.layout.sessions_dir)
                .join(&LAUNCH.import_dir),
            self.workspace(),
        ] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let hook = native_tools::write_pi_hook(&self.layout)?;
        let profile = profiles::render_pi(
            &self.model,
            self.tools.as_ref(),
            launch,
            &hook,
            command_prefix,
        )?;
        write_atomic(
            &agent.join(&PI_SESSION.layout.models),
            profile.models_json.as_bytes(),
        )?;
        write_atomic(
            &agent.join(&PI_SESSION.layout.settings),
            profile.settings_json.as_bytes(),
        )?;
        // Pi's pinned ACP adapter ignores `mcpServers` on session requests, so EVY's endpoint
        // goes in Pi's own profile. The file holds this launch's credential and nothing older.
        write_atomic_private(
            &agent.join(&PI_SESSION.layout.mcp),
            profile.mcp_json.as_bytes(),
        )?;
        write_atomic(
            &agent.join(&PI_SESSION.layout.system_prompt),
            profile.system_md.as_bytes(),
        )?;
        Ok(())
    }

    async fn end_group(&self) {
        let group = self
            .group
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

#[async_trait]
impl RuntimeAdapter for PiAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Pi
    }

    fn file_home(&self) -> Option<PathBuf> {
        // The launcher gives Pi this `HOME`, and Pi expands `~` with it.
        native_tools::owner_home(self.installer.host())
    }

    fn context_window(&self) -> u64 {
        self.model.pi_context()
    }

    fn check_settings(&self) -> Result<()> {
        profiles::check_pi_settings(&self.model)
    }

    fn describe(&self) -> RuntimeDescription {
        let plan = install::packaged(RuntimeKind::Pi).ok();
        let dir = plan.map(|plan| plan.dir(self.installer.installs()));
        // What the next start runs, from the install as it would be (nothing is checked or written).
        let command = plan
            .zip(dir.as_ref())
            .and_then(|(plan, dir)| Installed::unchecked(plan, dir))
            .and_then(|installed| self.spec(&installed, None).ok());
        RuntimeDescription {
            kind: RuntimeKind::Pi,
            install: dir.map_or_default(|d| d.display().to_string()),
            command: command.map_or_default(|spec| spec.describe()),
            session_cwd: self.workspace().display().to_string(),
            versions: plan
                .and_then(|plan| plan.versions().ok())
                .unwrap_or_default(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking the Pi install…");
        self.installer
            .ensure(install::packaged(RuntimeKind::Pi)?, progress)
            .await?;
        let groups = self.native.ensure(&self.installer, progress).await?;
        progress.report("writing Pi settings…");
        self.write_config(&groups, None)?;
        self.native.keep(groups);
        Ok(())
    }

    async fn start(&self, log: LogSink, hook: HookEndpoint) -> Result<StartedRuntime> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log.clone();
        // A pi-acp an earlier start (or a crashed host) left running.
        self.stop().await?;
        // Verified before anything runs from it.
        let installed = self.installed()?;
        let groups = self.native.for_start(&self.installer).await?;
        // `prepare` wrote them already; rewriting keeps a manual edit from surviving a restart.
        let launch = self.launch_from(&installed, &hook, &groups)?;
        log.info(
            RuntimeKind::Pi.as_str(),
            format!("starting {}", launch.spec.describe()),
        );
        let agent = AcpConnection::launch(launch.spec.command(), log.clone(), &self.acp)
            .context("starting Pi")?;
        let group = agent.pid().context("pi-acp exited at once")?;
        *self
            .group
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(group);
        let started = StartedGroup {
            kind: RuntimeKind::Pi,
            name: "pi-acp",
            group,
            install: installed.dir(),
            record: &self.record_path(),
            log: &log,
        };
        let (conn, info) = started
            .finish(
                async { agent.initialize().await.context("starting Pi") },
                self.stop(),
            )
            .await?;
        Ok(StartedRuntime {
            conn,
            info,
            first_step: launch.first_step,
        })
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported session id {session_id:?}"
        );
        let path = self.import_path(session_id);
        let provider = profiles::pi_provider();
        let model = pi_session::SessionModel {
            provider: &provider.name,
            api: &provider.api,
            model: self.model.id(),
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

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        let log = self.log();
        if let Err(e) = conn.close_session(session_id).await {
            log.warn(
                RuntimeKind::Pi.as_str(),
                format!("closing session {session_id} failed: {e:#}"),
            );
        }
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

    async fn cleanup(&self, log: LogSink) -> Result<()> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log;
        self.end_recorded().await.map(drop)
    }
}

#[cfg(test)]
mod tests;
