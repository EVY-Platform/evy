//! Pi adapter: `@earendil-works/pi-coding-agent` + `pi-acp`, installed in EVY's data folder (see
//! [`install`]) and started as a child process, one per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | install the pinned Node, Pi and pi-acp if missing ([`install::Installer::ensure`]); render `models.json`, `settings.json`, `mcp.json`, `SYSTEM.md` into `<pi-home>/agent/` from `config/runtimes/pi/` and the settings (EVY-managed, overwritten each start); create the workspace |
//! | `start` | end a pi-acp an earlier start left running; check the install (`install::Installer::locate`); start `node <pi-acp>/dist/index.js` in its own process group, in the workspace, with `HOME` at `<pi-home>` (pi-acp keeps its session map in `$HOME/.pi/pi-acp/`, and both load skills from `$HOME/.agents/`), as the ACP child; record it in `runtimes/pi/process.json` |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `runtime::write_atomic`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the session's file |
//! | `stop` | SIGTERM to the process group (pi-acp and the Pi it started), wait within the stop wait, then SIGKILL; then the same for every process a command left running (marked with this launch's `runtimes/pi/commands.mark`, see [`process::MarkPlace`]) |
//! | `cleanup` | end the recorded process group, if it is still the one EVY started, and what its commands left running |
//!
//! The child's environment is the toolchain's allow-list plus the launch section of
//! `config/runtimes/pi/install.json`: nothing from the owner's own Node or Pi setup (`~/.pi`,
//! `~/.npm`, `NODE_OPTIONS`, `PI_*`) reaches it.
//!
//! Native tools (`native_tools.pi` in the settings, packaged with `files`, `shell` and `browser`) run only behind EVY's gate,
//! `runtimes/pi/evy-approval.ts` (see [`policy`]): `prepare` stages it, every `start` verifies it,
//! writes this launch's gate file, names the file in `EVY_GATE_CONFIG` and the extension in
//! `settings.json`. A missing or modified gate leaves the extension out: Pi then runs with EVY's
//! tools only.
//!
//! Facts: `NPM_CONFIG_OFFLINE=true` is set at launch; `defaultTools: []` keeps Pi's
//! built-in tools off by themselves; EVY's gate extension activates the file tools and `bash` once
//! its hook is installed, and the managed `mcp.json` supplies EVY's tools. Pi's own `HOME` stays in
//! EVY's data folder; the gate runs each command with the owner's `HOME` and `PATH` instead (see
//! `policy::CommandEnvironment`).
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
use crate::config::{
    AcpSettings, DataLayout, HostConfig, ModelSettings, PiLifecycle, ToolSettings,
};
use crate::contracts::PI_SESSION;
use crate::record::now_ms;
use crate::runtime::browser::{self, BrowserChoice};
use crate::runtime::install::{self, Installed, Installer};
use crate::runtime::policy::{Activation, CommandEnvironment, GateEndpoint, GateLaunch, ToolGroup};
use crate::runtime::process::{self, LaunchSpec, ProcessRecord};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    path_text, pi_session, policy, profiles, valid_session_id, write_atomic, write_atomic_private,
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
    /// The native tool groups the settings enable.
    groups: Vec<ToolGroup>,
    /// The permission route the gate asks; without one no native tool is activated.
    gate: Option<GateEndpoint>,
    /// The browser the browser tools attach to, when not the owner's own.
    browser: Option<BrowserChoice>,
    timing: ToolSettings,
    /// The sink handed to the last `start` or `cleanup`, for `discard_session` and `stop` log
    /// lines.
    log: Mutex<LogSink>,
    /// The process group of the running pi-acp.
    group: Mutex<Option<u32>>,
}

impl PiAdapter {
    /// Never fails: a missing or broken install shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig) -> Self {
        let layout = config.layout();
        PiAdapter {
            installer: Installer::new(layout.installs_dir(), &config.settings),
            layout,
            model: config.settings.model().clone(),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.pi().clone(),
            tools: None,
            groups: config.settings.native_tools(RuntimeKind::Pi).to_vec(),
            gate: None,
            browser: config.browser.clone(),
            timing: config.settings.tools(),
            log: Mutex::new(LogSink::discard()),
            group: Mutex::new(None),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    /// The permission route the gate asks (the engine passes Pi's adapter credential).
    #[must_use]
    pub fn with_gate(mut self, gate: GateEndpoint) -> Self {
        self.gate = Some(gate);
        self
    }

    /// The same adapter with another host environment: what the runtime inherits and the owner's
    /// own `HOME` and `PATH` a command gets (tests that give commands a stand-in home).
    #[must_use]
    pub fn with_host(mut self, host: install::HostEnvironment) -> Self {
        self.installer = self.installer.with_host(host);
        self
    }

    /// The same adapter with another installer (tests).
    #[cfg(test)]
    fn with_installer(mut self, installer: Installer) -> Self {
        self.installer = installer;
        self
    }

    /// Writes the profile and returns how the next start runs pi-acp from the verified install.
    /// With a native tool group on, verifies the staged gate first: only an intact gate is named
    /// in the profile and the environment; otherwise Pi starts with EVY's tools alone and `log`
    /// says why.
    pub fn launch(&self, log: &LogSink) -> Result<LaunchSpec> {
        self.launch_from(&self.installed()?, log)
    }

    /// The verified install.
    fn installed(&self) -> Result<Installed> {
        self.installer.locate(install::packaged(RuntimeKind::Pi)?)
    }

    fn launch_from(&self, installed: &Installed, log: &LogSink) -> Result<LaunchSpec> {
        let workspace = self.workspace();
        let (groups, browser) = browser::launch_groups(
            RuntimeKind::Pi,
            &self.groups,
            &self.installer,
            self.browser.as_ref(),
            log,
        );
        let activation = policy::activate(
            &self.layout,
            RuntimeKind::Pi,
            &groups,
            self.gate.as_ref(),
            self.timing,
            &GateLaunch {
                workspace,
                program: None,
                commands: CommandEnvironment::owner(
                    RuntimeKind::Pi,
                    self.installer.host(),
                    LAUNCH.env.keys(),
                )
                .marked(self.command_marks().create()?),
                browser,
            },
            log,
        );
        self.write_config(activation.as_ref())?;
        self.spec(installed, activation.as_ref())
    }

    /// How pi-acp runs the profile as it is on disk, with no gate named: no profile write and no
    /// staging (tests that edit the profile before a start).
    pub fn run_spec(&self) -> Result<LaunchSpec> {
        self.spec(&self.installed()?, None)
    }

    fn spec(&self, installed: &Installed, activation: Option<&Activation>) -> Result<LaunchSpec> {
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
        env.extend(activation.map(|a| {
            let (name, value) = a.env();
            (name.into(), value.into())
        }));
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

    /// The mark of what this runtime's commands leave running.
    fn command_marks(&self) -> process::MarkPlace {
        policy::command_marks(&self.layout, RuntimeKind::Pi)
    }

    /// Ends the recorded pi-acp (one a crashed host left running), then what the commands of
    /// the last launch left running (a server started with `&`), each within the stop wait.
    async fn end_recorded(&self) -> Result<()> {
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

    /// Where `import_history` writes `session_id`.
    /// Finds the files of a session to discard: the imported file, or else the native file whose
    /// header names it. A file an earlier version wrote may have an id up to the legacy length,
    /// longer than a new import may use; any other id finds nothing (`None`).
    fn session_lookup(&self, session_id: &str) -> Option<impl FnOnce() -> Vec<PathBuf> + use<>> {
        if !valid_session_id(session_id, self.lifecycle.legacy_session_id_bytes) {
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

    /// Write the EVY-managed config files and create Pi's folders.
    fn write_config(&self, gate: Option<&Activation>) -> Result<()> {
        let agent = self.agent_dir();
        for dir in [
            agent
                .join(&PI_SESSION.layout.sessions_dir)
                .join(&LAUNCH.import_dir),
            self.workspace(),
        ] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let profile = profiles::render_pi(&self.model, self.tools.as_ref(), gate)?;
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
        )
    }

    /// Ends the running pi-acp's process group: SIGTERM, the stop wait, then SIGKILL.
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

/// Every `*.jsonl` under `dir` whose header `id` is `session_id`.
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
        // A failure shows at `start`, which then leaves the browser tools out and logs why.
        let _ = browser::ensure(
            &self.groups,
            &self.installer,
            self.browser.as_ref(),
            progress,
        )
        .await;
        progress.report("writing Pi settings…");
        if !self.groups.is_empty() && self.gate.is_some() {
            // A failure here shows at `start`, which then runs without native tools and logs why.
            let _ = policy::stage(&self.layout, RuntimeKind::Pi);
        }
        self.write_config(None)
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log.clone();
        // A pi-acp an earlier start (or a crashed host) left running.
        self.stop().await?;
        // Verified before anything runs from it.
        let installed = self.installed()?;
        // `prepare` wrote them already; rewriting keeps a manual edit from surviving a restart.
        let spec = self.launch_from(&installed, &log)?;
        log.info(
            RuntimeKind::Pi.as_str(),
            format!("starting {}", spec.describe()),
        );
        let (conn, info) = AcpConnection::spawn(spec.command(), log.clone(), &self.acp)
            .await
            .context("starting Pi")?;
        if let Some(pid) = conn.pid() {
            *self
                .group
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pid);
            let marker = path_text(installed.dir())?;
            if let Err(e) =
                ProcessRecord::new(pid, marker).and_then(|r| r.write(&self.record_path()))
            {
                log.warn(
                    RuntimeKind::Pi.as_str(),
                    format!("recording pi-acp failed: {e:#}"),
                );
            }
        }
        Ok(StartedRuntime { conn, info })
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

    async fn stop(&self) -> Result<()> {
        // The client has exited (or was killed); pi-acp normally exits with it.
        self.end_group().await;
        self.end_recorded().await
    }

    async fn cleanup(&self, log: LogSink) -> Result<()> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log;
        self.end_recorded().await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::contracts::fill;

    /// `config/fixtures/host/pi.json`.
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
        args: Vec<String>,
        path_first: Vec<String>,
        home: String,
        agent: String,
        workspace: String,
        env: BTreeMap<String, String>,
        /// The host process's own variables.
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

    fn adapter() -> PiAdapter {
        let h = &FX.host;
        PiAdapter::new(&HostConfig::new(&h.name, &h.data_dir))
    }

    /// An adapter writing below `root`.
    fn adapter_in(root: &Path) -> PiAdapter {
        PiAdapter::new(&HostConfig::new(&FX.host.name, root))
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
        let config = HostConfig::new(&FX.host.name, root);
        let installer = Installer::new(config.layout().installs_dir(), &config.settings)
            .with_host(install::HostEnvironment::from_vars(vars));
        let a = PiAdapter::new(&config).with_installer(installer);
        let plan = install::packaged(RuntimeKind::Pi).unwrap();
        let installed =
            Installed::unchecked(plan, &plan.dir(&config.layout().installs_dir())).unwrap();
        (a, installed)
    }

    /// pi-acp runs from the install, in the workspace, with `HOME` and its agent directory in
    /// the data folder, and only the allowed part of the host's environment.
    #[test]
    fn the_launch_keeps_pi_in_the_data_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let l = &FX.launch;
        let (a, installed) = launching(tmp.path());
        let spec = a.launch_from(&installed, &LogSink::discard()).unwrap();
        let install = installed.dir().to_str().unwrap();
        let at = |t: &str| PathBuf::from(fill(t, &[("install", install)]));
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

    /// A start checks the install before anything runs.
    #[tokio::test]
    async fn a_start_without_an_install_runs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, _) = launching(tmp.path());
        let error = a.start(LogSink::discard()).await.err().unwrap();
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
        a.write_config(None).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let expected = profiles::render_pi(&a.model, Some(&endpoint), None).unwrap();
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
        a.write_config(None).unwrap();
        let agent = tmp.path().join(&l.agent);
        assert!(agent.join(&l.sessions).is_dir());
        assert!(tmp.path().join(&l.workspace).is_dir());
        let expected = profiles::render_pi(&a.model, None, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.system)).unwrap(),
            expected.system_md
        );
        // EVY-managed: overwritten on every start.
        std::fs::write(agent.join(&l.settings), &FX.stale_files.settings).unwrap();
        a.write_config(None).unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.settings)).unwrap(),
            expected.settings_json
        );
        assert_eq!(
            std::fs::read_to_string(agent.join(&l.models)).unwrap(),
            expected.models_json
        );
    }

    /// Imports record the resolved model, not the packaged one.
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
        let a = PiAdapter::new(&HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings));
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
        // Never rewrites an existing session file.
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

    /// New imports take ids up to the shared limit; files an earlier version wrote with ids up to
    /// the legacy length are still found and discarded; longer ids find nothing. Pi itself
    /// reopens a session by the id in its file header, so reopening checks no length.
    #[tokio::test]
    async fn session_id_lengths_for_import_and_discard() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter_in(tmp.path());
        let id = |len: usize| FX.session_ids.filler.repeat(len);
        let new = a.lifecycle.session_id_bytes;
        let legacy = a.lifecycle.legacy_session_id_bytes;
        assert!(new < legacy);
        a.import_history(&id(new), &[]).await.unwrap();
        assert!(a.import_history(&id(new + 1), &[]).await.is_err());
        // Files an earlier version wrote, up to the legacy length and one byte past it.
        for len in [new + 1, legacy, legacy + 1] {
            std::fs::write(a.import_path(&id(len)), b"").unwrap();
        }
        for len in [new, new + 1, legacy] {
            let lookup = a.session_lookup(&id(len)).expect("a findable id");
            assert_eq!(lookup(), vec![a.import_path(&id(len))], "{len} bytes");
        }
        assert!(a.session_lookup(&id(legacy + 1)).is_none());
        // Nothing was deleted or rewritten by looking.
        for len in [new + 1, legacy, legacy + 1] {
            assert!(a.import_path(&id(len)).exists(), "{len} bytes");
        }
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

    /// With the files group on and an intact gate, a launch names the gate's file in the
    /// environment and loads the extension from its staged path; the install stays the same. A
    /// modified gate leaves all of that out.
    #[test]
    fn launch_activates_only_an_intact_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let (plain, installed) = launching(tmp.path());
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Pi, &[ToolGroup::Files])
            .unwrap();
        let config = HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings);
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let a = PiAdapter::new(&config)
            .with_installer(plain.installer.clone())
            .with_gate(gate);
        let log = LogSink::discard();
        // The same folders: launch the plain adapter first, or it rewrites the profile.
        let program = plain.launch_from(&installed, &log).unwrap().program;
        let staged = policy::stage(&a.layout, RuntimeKind::Pi).unwrap();
        let (variable, credential) = staged.env();

        let spec = a.launch_from(&installed, &log).unwrap();
        assert_eq!(spec.program, program);
        assert_eq!(
            spec.env_value(&variable).map(PathBuf::from),
            Some(PathBuf::from(&credential))
        );
        assert!(staged.credential().is_file());
        let settings_file = a.agent_dir().join(&PI_SESSION.layout.settings);
        let extension = staged.source().display().to_string();
        assert!(
            std::fs::read_to_string(&settings_file)
                .unwrap()
                .contains(&extension)
        );

        std::fs::write(staged.source(), "export default function () {}\n").unwrap();
        let spec = a.launch_from(&installed, &log).unwrap();
        assert_eq!(spec.env_value(&variable), None);
        assert!(
            !std::fs::read_to_string(&settings_file)
                .unwrap()
                .contains(&extension)
        );
    }

    /// Turning native tools off over a profile a launch with them on wrote (README "To turn
    /// commands off"): with `native_tools.pi` empty and the gate still intact, the next launch
    /// names no gate in the environment and rewrites the profile to the one without native
    /// tools, EVY's tool server included. Turning them on again names the gate again.
    #[test]
    fn a_launch_with_native_tools_off_drops_the_gate_from_an_existing_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let (plain, installed) = launching(tmp.path());
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let tools = ToolEndpoint::fixture();
        let adapter = |groups: &[ToolGroup]| {
            let settings = crate::config::Settings::defaults()
                .with_native_tools(RuntimeKind::Pi, groups)
                .unwrap();
            let config = HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings);
            PiAdapter::new(&config)
                .with_installer(plain.installer.clone())
                .with_gate(gate.clone())
                .with_tools(tools.clone())
        };
        let on = [ToolGroup::Files, ToolGroup::Shell];
        let staged = policy::stage(&plain.layout, RuntimeKind::Pi).unwrap();
        let (variable, _) = staged.env();
        let extension = staged.source().display().to_string();
        let agent = plain.agent_dir();
        let read = |file: &str| std::fs::read_to_string(agent.join(file)).unwrap();
        let log = LogSink::discard();

        let spec = adapter(&on).launch_from(&installed, &log).unwrap();
        assert!(spec.env_value(&variable).is_some());
        assert!(read(&PI_SESSION.layout.settings).contains(&extension));

        let off = adapter(&[]);
        let spec = off.launch_from(&installed, &log).unwrap();
        assert_eq!(spec.env_value(&variable), None);
        let expected = profiles::render_pi(&off.model, Some(&tools), None).unwrap();
        assert_eq!(read(&PI_SESSION.layout.settings), expected.settings_json);
        assert_eq!(read(&PI_SESSION.layout.mcp), expected.mcp_json);
        assert!(!read(&PI_SESSION.layout.settings).contains(&extension));

        let spec = adapter(&on).launch_from(&installed, &log).unwrap();
        assert!(spec.env_value(&variable).is_some());
        assert!(read(&PI_SESSION.layout.settings).contains(&extension));
    }
}
