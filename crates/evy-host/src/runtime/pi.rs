//! Pi adapter: `@earendil-works/pi-coding-agent` + `pi-acp`, installed in EVY's data folder (see
//! [`install`]) and started as a child process, one per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | install the pinned Node, Pi and pi-acp if missing ([`install::Installer::ensure`]); write EVY's hook to `<data>/hooks/` and render `models.json`, `settings.json`, `mcp.json`, `SYSTEM.md` into `<pi-home>/agent/` from `config/runtimes/pi/` and the settings (EVY-managed, overwritten each start); create the workspace |
//! | `start` | end a pi-acp an earlier start left running; check the install (`install::Installer::locate`); write the hook and the profile again; start `node <pi-acp>/dist/index.js` in its own process group, in the workspace, with `HOME` at `<pi-home>` (pi-acp keeps its session map in `$HOME/.pi/pi-acp/`, and both load skills from `$HOME/.agents/`) and this launch's hook address and token, as the ACP child; record it in `runtimes/pi/process.json`, then run ACP's `initialize`. A start that fails leaves nothing running |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `runtime::write_atomic`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the session's file |
//! | `stop` | SIGTERM to the process group (pi-acp and the Pi it started), wait within the stop wait, then SIGKILL; then the same for every process a command left running (marked with this launch's `runtimes/pi/commands.mark`, see [`process::MarkPlace`]) |
//! | `cleanup` | end the recorded process group, if it is still the one EVY started, and what its commands left running |
//!
//! The child's environment is the toolchain's allow-list plus the launch section of
//! `config/runtimes/pi/install.json`: nothing from the owner's own Node or Pi setup (`~/.pi`,
//! `~/.npm`, `NODE_OPTIONS`, `PI_*`) reaches it.
//!
//! Every tool call goes through EVY's hook, `runtimes/pi/evy-hook.ts` (see [`native_tools`]),
//! which `settings.json` names on every launch; `!extensions/**` there keeps Pi from loading
//! anything else from `agent/extensions/`. A hook that does not load never attaches, and the
//! engine sends no prompt to a session whose hook has not attached.
//!
//! Facts: `NPM_CONFIG_OFFLINE=true` is set at launch; `defaultTools` turns on the built-in tools of
//! the enabled groups (`native_tools.pi` in the settings, packaged with `files`, `shell` and
//! `browser`) and no other; the managed `mcp.json` supplies EVY's tools and the browser's server.
//! pi-acp starts a `pi` per session, which inherits pi-acp's environment and so the hook's
//! address and token. Pi's own `HOME` stays in EVY's data folder; a command runs with the owner's
//! instead (see `runtime::commands`).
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
use crate::api::LogSink;
use crate::config::{AcpSettings, DataLayout, HostConfig, ModelSettings, PiLifecycle};
use crate::contracts::PI_SESSION;
use crate::record::now_ms;
use crate::runtime::browser::{FirstStep, LaunchGroups, NativeLaunch};
use crate::runtime::install::{self, Installed, Installer};
use crate::runtime::native_tools::{CommandEnvironment, HookEndpoint};
use crate::runtime::process::{self, LaunchSpec, StartedGroup};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    native_tools, path_text, pi_session, profiles, valid_session_id, write_atomic,
    write_atomic_private,
};
use crate::tools::ToolEndpoint;

/// The `launch` section of `config/runtimes/pi/install.json`. Templates may name the install's
/// values, `{home}` (Pi's `HOME`) and `{agent}` (its agent directory).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PiLaunch {
    program: String,
    args: Vec<String>,
    /// In front of the search path.
    path: Vec<String>,
    env: BTreeMap<String, String>,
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
        let command_prefix = (self.command_environment())
            .and_then(|commands| super::commands::prefix(&commands))
            .context("preparing EVY's command prefix")?;
        self.write_config(groups, Some(&command_prefix))?;
        Ok(Launch {
            spec: self.spec(installed, Some(hook))?,
            first_step: groups.browser.first_step.clone(),
        })
    }

    /// What a command of one launch runs with, under a mark of its own.
    fn command_environment(&self) -> Result<CommandEnvironment> {
        let host = self.installer.host();
        let mark = self.command_marks().create()?;
        Ok(CommandEnvironment::owner(host, LAUNCH.env.keys(), mark))
    }

    /// pi-acp's command and environment; `hook` is `None` only to describe it.
    fn spec(&self, installed: &Installed, hook: Option<&HookEndpoint>) -> Result<LaunchSpec> {
        let home = self.layout.pi_home();
        let agent = self.agent_dir();
        let extra = [("home", path_text(&home)?), ("agent", path_text(&agent)?)];
        let mut env = installed.environment(
            self.installer.host(),
            &[],
            &LAUNCH.path,
            &LAUNCH.env,
            &extra,
        )?;
        env.extend(HookEndpoint::launch_env(hook));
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

    /// The workspace: pi-acp's working folder and every session's cwd.
    fn workspace(&self) -> PathBuf {
        self.layout.pi_workspace()
    }

    fn record_path(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Pi)
            .join(&LAUNCH.record)
    }

    fn command_marks(&self) -> process::MarkPlace {
        native_tools::command_marks(&self.layout, RuntimeKind::Pi)
    }

    /// Ends the recorded pi-acp (one a crashed host left running), then what the commands of
    /// the last launch left running (a server started with `&`), each within the stop wait.
    async fn end_recorded(&self) -> Result<super::LeftRunning> {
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
        Some(self.layout.pi_home())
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

    async fn stop(&self) -> Result<super::LeftRunning> {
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
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::runtime::block_atomic_write;
    use crate::runtime::browser::BrowserTarget;
    use crate::runtime::native_tools::ToolGroup;
    use crate::runtime::process::ProcessRecord;
    use crate::runtime::tests::{in_install, started};
    use serde_json::json;

    use crate::contracts::fill;

    impl PiAdapter {
        fn launch_now(&self) -> LaunchGroups {
            self.native.now(&self.installer)
        }
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        host: HostFixture,
        import_path: ImportPath,
        layout: Layout,
        /// Octal permission bits of the owner-only MCP config.
        private_mode: String,
        stale_files: StaleFiles,
        model_override: ModelOverride,
        import: Import,
        native: Native,
        session_ids: SessionIds,
        launch: LaunchCase,
    }

    /// The launch of a pre-seeded install; `{install}` is its folder, other paths are below the
    /// data folder.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LaunchCase {
        installs: String,
        program: String,
        /// In place of `program`: leaves a process running in its group, and exits on the first
        /// ACP request, having copied its record to `recorded` in the workspace.
        fake_program: String,
        args: Vec<String>,
        path_first: Vec<String>,
        home: String,
        agent: String,
        workspace: String,
        env: BTreeMap<String, String>,
        host_env: BTreeMap<String, String>,
        absent: Vec<String>,
        passed: Vec<String>,
        versions: BTreeMap<String, String>,
        command_tail: String,
        not_installed: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostFixture {
        name: String,
        data_dir: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ImportPath {
        session_id: String,
        path: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Layout {
        agent: String,
        sessions: String,
        workspace: String,
        mcp: String,
        system: String,
        settings: String,
        models: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StaleFiles {
        mcp: String,
        settings: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ModelOverride {
        variable: String,
        model: String,
        session_id: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Import {
        session_id: String,
        turn: HistoryTurn,
        recalled: String,
        header_prefix: String,
        cwd_field: String,
        lines: usize,
        refused_ids: Vec<String>,
    }

    /// Pi's own session files; `{sid}` is the session id.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Native {
        dir: String,
        session_id: String,
        file: String,
        header: String,
        decoy_file: String,
        decoy_header: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SessionIds {
        valid: Vec<String>,
        invalid: Vec<String>,
        /// Repeated up to (and past) the length limit.
        filler: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/pi.json")).unwrap()
    });

    fn config_in(root: &Path) -> HostConfig {
        HostConfig::new(&FX.host.name, root, BrowserTarget::idle(root))
    }

    fn adapter() -> PiAdapter {
        let h = &FX.host;
        PiAdapter::new(&config_in(Path::new(&h.data_dir)))
    }

    fn adapter_in(root: &Path) -> PiAdapter {
        PiAdapter::new(&config_in(root))
    }

    #[test]
    fn names_and_description() {
        let l = &FX.launch;
        let a = adapter();
        let d = a.describe();
        let data = Path::new(&FX.host.data_dir);
        assert_eq!(d.kind, RuntimeKind::Pi);
        assert_eq!(Path::new(&d.session_cwd), data.join(&l.workspace));
        assert!(Path::new(&d.install).starts_with(data.join(&l.installs)));
        assert!(d.command.ends_with(&l.command_tail), "{}", d.command);
        assert_eq!(d.versions, l.versions);
        assert_eq!(a.kind(), RuntimeKind::Pi);
        assert_eq!(
            adapter().import_path(&FX.import_path.session_id),
            Path::new(&FX.import_path.path)
        );
    }

    /// An adapter below `root` whose host process has the fixture's environment, and the install
    /// it would launch (pre-seeded: nothing is downloaded).
    fn launching(root: &Path) -> (PiAdapter, Installed) {
        let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = FX
            .launch
            .host_env
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        vars.extend(std::env::var_os("PATH").map(|p| ("PATH".into(), p)));
        let config = config_in(root);
        let installer = Installer::new(
            config.layout().installs_dir(),
            &config.settings,
            install::HostEnvironment::from_vars(vars),
        );
        let a = PiAdapter::new(&config).with_installer(installer);
        let plan = install::packaged(RuntimeKind::Pi).unwrap();
        let installed =
            Installed::unchecked(plan, &plan.dir(&config.layout().installs_dir())).unwrap();
        (a, installed)
    }

    #[test]
    fn the_launch_keeps_pi_in_the_data_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let l = &FX.launch;
        let (a, installed) = launching(tmp.path());
        let Launch { spec, .. } = a
            .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
            .unwrap();
        let at = |t: &str| in_install(t, &installed);
        assert_eq!(spec.program, at(&l.program));
        let args: Vec<PathBuf> = spec.args.iter().map(PathBuf::from).collect();
        assert_eq!(args, l.args.iter().map(|a| at(a)).collect::<Vec<_>>());
        assert_eq!(spec.cwd, tmp.path().join(&l.workspace));
        assert!(spec.cwd.is_dir());
        let value = |name: &str| {
            spec.env_value(name)
                .map(|v| v.to_string_lossy().into_owned())
        };
        assert_eq!(
            value("HOME").map(PathBuf::from),
            Some(tmp.path().join(&l.home))
        );
        assert_eq!(
            value("PI_CODING_AGENT_DIR").map(PathBuf::from),
            Some(tmp.path().join(&l.agent))
        );
        assert_eq!(a.agent_dir(), tmp.path().join(&l.agent));
        for (name, want) in &l.env {
            assert_eq!(value(name).as_deref(), Some(want.as_str()), "{name}");
        }
        for name in &l.absent {
            assert_eq!(value(name), None, "{name}");
        }
        for name in &l.passed {
            assert_eq!(value(name), l.host_env.get(name).cloned(), "{name}");
        }
        let path: Vec<PathBuf> = std::env::split_paths(&value("PATH").unwrap()).collect();
        let first: Vec<PathBuf> = l.path_first.iter().map(|p| at(p)).collect();
        assert_eq!(path[..first.len()], first[..]);
    }

    #[tokio::test]
    async fn a_start_without_an_install_runs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, _) = launching(tmp.path());
        let error = a
            .start(LogSink::discard(), HookEndpoint::fixture())
            .await
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains(&FX.launch.not_installed),
            "{error:#}"
        );
        assert!(a.group.lock().unwrap().is_none());
    }

    #[test]
    fn writes_the_tool_server_into_an_owner_only_mcp_config() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let endpoint = ToolEndpoint::fixture();
        let a = adapter_in(tmp.path()).with_tools(endpoint.clone());
        let path = tmp.path().join(&FX.layout.agent).join(&FX.layout.mcp);
        // A file left by an earlier launch is replaced, not merged.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &FX.stale_files.mcp).unwrap();
        a.write_config(&a.launch_now(), None).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let hook = native_tools::write_pi_hook(&a.layout).unwrap();
        let expected =
            profiles::render_pi(&a.model, Some(&endpoint), &a.launch_now(), &hook, None).unwrap();
        assert_eq!(written, expected.mcp_json);
        let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
        assert_eq!(
            path.metadata().unwrap().permissions().mode() & 0o777,
            private
        );
    }

    #[test]
    fn writes_config_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let l = &FX.layout;
        let a = adapter_in(tmp.path());
        a.write_config(&a.launch_now(), None).unwrap();
        let agent = tmp.path().join(&l.agent);
        assert!(agent.join(&l.sessions).is_dir());
        assert!(tmp.path().join(&l.workspace).is_dir());
        let hook = native_tools::write_pi_hook(&a.layout).unwrap();
        let expected = profiles::render_pi(&a.model, None, &a.launch_now(), &hook, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.system)).unwrap(),
            expected.system_md
        );
        // EVY-managed: overwritten on every start.
        std::fs::write(agent.join(&l.settings), &FX.stale_files.settings).unwrap();
        a.write_config(&a.launch_now(), None).unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.settings)).unwrap(),
            expected.settings_json
        );
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.models)).unwrap(),
            expected.models_json
        );
    }

    #[tokio::test]
    async fn import_records_the_configured_model() {
        let tmp = tempfile::tempdir().unwrap();
        let o = &FX.model_override;
        let settings =
            crate::config::Settings::resolve(&crate::config::Environment::from_pairs([(
                o.variable.as_str(),
                o.model.as_str(),
            )]))
            .unwrap();
        let a = PiAdapter::new(&config_in(tmp.path()).with_settings(settings));
        a.import_history(&o.session_id, &[]).await.unwrap();
        let text = std::fs::read_to_string(a.import_path(&o.session_id)).unwrap();
        let change: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(change["modelId"], o.model.as_str());
        assert_eq!(change["provider"], profiles::pi_provider().name.as_str());
    }

    #[tokio::test]
    async fn import_writes_a_new_file_only() {
        let tmp = tempfile::tempdir().unwrap();
        let i = &FX.import;
        let a = adapter_in(tmp.path());
        let turns = vec![i.turn.clone()];
        a.import_history(&i.session_id, &turns).await.unwrap();
        let text = std::fs::read_to_string(a.import_path(&i.session_id)).unwrap();
        assert!(text.starts_with(&i.header_prefix));
        let workspace = a.workspace();
        let cwd = fill(&i.cwd_field, &[("workspace", workspace.to_str().unwrap())]);
        assert!(text.contains(&cwd), "{text}");
        assert!(text.contains(&i.recalled));
        assert_eq!(text.lines().count(), i.lines);
        assert!(a.import_history(&i.session_id, &turns).await.is_err());
        for refused in &i.refused_ids {
            assert!(
                a.import_history(refused, &turns).await.is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn finds_native_session_files_by_header() {
        let n = &FX.native;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(&n.dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sid = n.session_id.as_str();
        let native = dir.join(fill(&n.file, &[("sid", sid)]));
        std::fs::write(&native, fill(&n.header, &[("sid", sid)])).unwrap();
        // Same id in the name, different header: not ours.
        std::fs::write(
            dir.join(fill(&n.decoy_file, &[("sid", sid)])),
            &n.decoy_header,
        )
        .unwrap();
        let mut found = Vec::new();
        find_session_files(tmp.path(), sid, &mut found);
        assert_eq!(found, vec![native]);
    }

    /// Imports take ids up to the shared limit, and only such ids are found for discarding. Pi
    /// itself reopens a session by the id in its file header, so reopening checks no length.
    #[tokio::test]
    async fn session_id_lengths_for_import_and_discard() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter_in(tmp.path());
        let id = |len: usize| FX.session_ids.filler.repeat(len);
        let max = a.lifecycle.session_id_bytes;
        a.import_history(&id(max), &[]).await.unwrap();
        assert!(a.import_history(&id(max + 1), &[]).await.is_err());
        std::fs::write(a.import_path(&id(max + 1)), b"").unwrap();
        let lookup = a.session_lookup(&id(max)).expect("a findable id");
        assert_eq!(lookup(), vec![a.import_path(&id(max))]);
        assert!(a.session_lookup(&id(max + 1)).is_none());
        assert!(a.import_path(&id(max + 1)).exists());
    }

    #[test]
    fn session_id_check() {
        let ids = &FX.session_ids;
        let max = adapter().lifecycle.session_id_bytes;
        for ok in &ids.valid {
            assert!(valid_session_id(ok, max), "{ok:?}");
        }
        assert!(valid_session_id(&ids.filler.repeat(max), max));
        let too_long = ids.filler.repeat(max + 1);
        for bad in ids.invalid.iter().chain([&too_long]) {
            assert!(!valid_session_id(bad, max), "{bad:?}");
        }
    }

    fn with_groups(root: &Path, plain: &PiAdapter, groups: &[ToolGroup]) -> PiAdapter {
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Pi, groups)
            .unwrap();
        let config = config_in(root).with_settings(settings);
        PiAdapter::new(&config).with_installer(plain.installer.clone())
    }

    /// Every launch gives pi-acp this launch's address and token; the enabled groups' built-in
    /// tools are Pi's default tools.
    #[test]
    fn every_launch_passes_this_launchs_address_and_token() {
        let tmp = tempfile::tempdir().unwrap();
        let (plain, installed) = launching(tmp.path());
        let read = |file: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(plain.agent_dir().join(file)).unwrap())
                .unwrap()
        };
        let hook = HookEndpoint::fixture();
        let all = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];
        for groups in [&all[..], &[ToolGroup::Browser]] {
            let a = with_groups(tmp.path(), &plain, groups);
            let Launch { spec, .. } = a.launch_from(&installed, &hook, &a.launch_now()).unwrap();
            for (name, value) in hook.env() {
                assert_eq!(spec.env_value(&name), Some(std::ffi::OsStr::new(&value)));
            }
            let settings = read(&PI_SESSION.layout.settings);
            assert_eq!(
                settings["defaultTools"],
                json!(native_tools::builtin_tools(RuntimeKind::Pi, groups))
            );
        }
    }

    #[tokio::test]
    async fn a_start_without_the_browser_server_runs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, _) = launching(tmp.path());
        a.installer
            .seed(install::packaged(RuntimeKind::Pi).unwrap());
        let error = a
            .start(LogSink::discard(), HookEndpoint::fixture())
            .await
            .unwrap_err();
        let missing = a.native.for_start(&a.installer).await.unwrap_err();
        assert_eq!(format!("{error:#}"), format!("{missing:#}"));
        assert!(a.group.lock().unwrap().is_none());
    }

    /// `launching`, with the fixture's `fake_program` in place of Node.
    fn launching_fake(root: &Path) -> PiAdapter {
        use std::os::unix::fs::PermissionsExt as _;
        let (a, installed) = launching(root);
        a.installer
            .seed(install::packaged(RuntimeKind::Pi).unwrap());
        crate::runtime::browser::seed_server(&a.installer);
        let program = in_install(&FX.launch.program, &installed);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, &FX.launch.fake_program).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        a
    }

    /// Without its record a crashed host's pi-acp could not be ended, so the start fails and
    /// ends it.
    #[tokio::test]
    async fn a_pi_that_cannot_be_recorded_fails_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let a = launching_fake(tmp.path());
        block_atomic_write(&a.record_path());
        let (result, group, _) = started(&a).await;
        let error = format!("{:#}", result.expect_err("the start fails"));
        assert!(error.contains("recording pi-acp"), "{error}");
        assert!(!process::group_alive(group.0));
        assert!(a.group.lock().unwrap().is_none());
        assert!(!a.record_path().exists());
    }

    /// pi-acp is on record before it is asked anything, and a failed handshake ends all of its
    /// group, not only pi-acp.
    #[tokio::test]
    async fn a_failed_handshake_leaves_nothing_running() {
        let tmp = tempfile::tempdir().unwrap();
        let a = launching_fake(tmp.path());
        let (result, group, _) = started(&a).await;
        let error = format!("{:#}", result.expect_err("the start fails"));
        assert!(error.contains("starting Pi"), "{error}");
        let recorded = ProcessRecord::read(&a.workspace().join("recorded")).unwrap();
        assert_eq!(recorded.pid, group.0);
        assert!(!process::group_alive(group.0));
        assert!(a.group.lock().unwrap().is_none());
        assert!(!a.record_path().exists());
    }

    /// A hook that cannot be written fails the launch: nothing is started without it.
    #[tokio::test]
    async fn a_hook_that_cannot_be_written_fails_the_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, installed) = launching(tmp.path());
        std::fs::write(a.layout.hooks_dir(), "").unwrap();
        let error = a
            .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains(&a.layout.hooks_dir().display().to_string()));
        assert!(
            a.start(LogSink::discard(), HookEndpoint::fixture())
                .await
                .is_err()
        );
        assert!(a.group.lock().unwrap().is_none());
    }

    /// A launch whose command prefix cannot be prepared (no mark can be written) fails.
    #[test]
    fn a_command_prefix_that_cannot_be_prepared_fails_the_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, installed) = launching(tmp.path());
        let dir = a.layout.runtime_dir(RuntimeKind::Pi);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        // Nothing to read or remove there, so only writing the mark fails.
        std::os::unix::fs::symlink(tmp.path().join("missing"), &dir).unwrap();
        let hook = HookEndpoint::fixture();
        let error = (a.launch_from(&installed, &hook, &a.launch_now()).err()).unwrap();
        assert!(
            format!("{error:#}").contains("preparing EVY's command prefix"),
            "{error:#}"
        );
    }

    #[test]
    fn a_command_runs_without_pis_launch_variables_and_with_the_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, installed) = launching(tmp.path());
        let launch = a
            .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
            .unwrap();
        let path = a.agent_dir().join(&PI_SESSION.layout.settings);
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let prefix = settings[native_tools::pi_command_setting()]
            .as_str()
            .unwrap();
        assert!(!prefix.ends_with('\n'));
        let mark = a.command_marks();
        let command = format!("printf '%s|' \"$HOME\" \"${}\"; printenv", mark.variable);
        let ran = std::process::Command::new("/bin/bash")
            .args(["-c", &format!("{prefix}\n{command}")])
            .env_clear()
            .envs(launch.spec.env.iter().map(|(k, v)| (k, v)))
            .env("PI_SET_BY_PI_ITSELF", "1")
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let ran = String::from_utf8(ran.stdout).unwrap();
        let value = std::fs::read_to_string(&mark.path).unwrap();
        let owner = &FX.launch.host_env["HOME"];
        assert!(ran.starts_with(&format!("{owner}|{value}|")), "{ran}");
        assert!(!ran.contains("PI_"), "{ran}");
        let hook = HookEndpoint::fixture().env();
        let launched = LAUNCH.env.keys().chain(hook.iter().map(|(name, _)| name));
        for name in launched.filter(|name| *name != "HOME") {
            let set = format!("{name}=");
            assert!(!ran.lines().any(|line| line.starts_with(&set)), "{name}");
        }
        assert!(!ran.contains(HookEndpoint::fixture().token()), "{ran}");
    }
}
