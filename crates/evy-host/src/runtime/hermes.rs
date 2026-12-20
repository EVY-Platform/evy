//! Hermes adapter: Hermes installed in EVY's data folder (see [`install`]), a long-lived
//! `hermes gateway run` child plus a disposable `hermes -p evy acp` process per ACP connection,
//! all in one process group.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | install the pinned uv, Python and Hermes if missing ([`install::Installer::ensure`]); render `<hermes-data>/profiles/evy/config.yaml` from `config/runtimes/hermes/config.yaml` and the settings; create the workspace |
//! | `start` | stop a gateway an earlier start (or a crashed host) left running, gracefully (a gateway left by a dead ACP process may still own a turn); check the install (`install::Installer::locate`); start the gateway in its own process group with `HERMES_HOME=<hermes-data>` and its lock folder in the data folder, output to `logs/hermes-gateway.log`, and record it in `runtimes/hermes/gateway.json`; then retry, within the start timeout, starting `hermes -p evy acp` in the gateway's group until `initialize` **and** `session/list` succeed (`hermes gateway status` can exit 0 while the gateway is down) |
//! | `import_history` | write JSON to `<hermes-data>/<import dir>/<session_id>.json`; run the install's Python with `HERMES_HOME=<profile>` and `PYTHONPATH=<hermes source>`, `IMPORT_SCRIPT` on stdin and the file as its argument; delete the JSON. No rename call: titles stay in EVY |
//! | `discard_session` | nothing (old sessions stay in the profile) |
//! | `stop` | SIGTERM to the group, wait within the stop timeout, then SIGKILL; remove the record and any control-socket folder the gateway left in a temporary folder; then end every process a command left running (marked with this launch's `runtimes/hermes/commands.mark`, see [`process::MarkPlace`]) |
//! | `cleanup` | the same for a gateway recorded by a host that crashed, if it is still that process, and what its commands left running |
//!
//! The children's environment is the toolchain's allow-list, the real `HOME` and the launch
//! section of `config/runtimes/hermes/install.json`: nothing from the owner's own Hermes setup
//! (`~/.hermes`, `HERMES_*`, `PYTHONPATH`) reaches it, and the gateway never takes the per-user
//! lock in `~/.local/state/hermes`.
//!
//! Native tools (`native_tools.hermes` in the settings, packaged with `files`, `shell` and `browser`) run only behind EVY's
//! gate, `runtimes/hermes/evy_policy.py` (see [`policy`]): `prepare` stages it; every `start`
//! verifies it, rewrites the gate file with the existing token, adds the group's toolsets to the
//! profile, names the gate file in `EVY_GATE_CONFIG` and launches the gateway *through* the gate
//! (`<python> <gate> gateway run`), which wraps Hermes' tool dispatch before the gateway starts.
//! A missing or modified gate means the plain gateway without those toolsets: chat and EVY's
//! tools keep working.
//!
//! Paths and versions come from `config/runtimes/hermes/install.json`, timings from
//! `config/timing.json`.
//!
//! Facts: the gateway (not `hermes acp`) owns `state.db` and runs turns, so closing the ACP
//! process's stdin does **not** cancel a turn. Re-importing an existing session id fails with
//! `revision_conflict` (the engine always passes a fresh id). Never write `state.db` directly.
//! Never hard-kill mid-turn (the session blocks for minutes behind a stale lock): `session/cancel`
//! and wait, close stdin, then stop the group. On SIGTERM the gateway exits after about two
//! seconds with status 1, by design. It opens no TCP port; its control socket is
//! `$HERMES_HOME/gateway.sock`, or, when that path is too long for a socket,
//! `hermes-gw-<hash>/control.sock` in a temporary folder, which it leaves behind on SIGTERM.
//! Capabilities: `loadSession`, `sessionCapabilities: {fork, list, resume}`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use data_encoding::HEXLOWER;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{
    AcpSettings, DataLayout, HermesLifecycle, HostConfig, ModelSettings, ToolSettings,
};
use crate::contracts::{HERMES_SESSION, SESSIONS, fill};
use crate::runtime::browser::{self, BrowserChoice};
use crate::runtime::install::{self, Installed, Installer};
use crate::runtime::policy::{Activation, CommandEnvironment, GateEndpoint, GateLaunch, ToolGroup};
use crate::runtime::process::{self, LaunchSpec, ProcessRecord};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    path_text, policy, profiles, valid_session_id, write_atomic, write_atomic_private,
};
use crate::tools::ToolEndpoint;

const IMPORT_SCRIPT: &str = include_str!("../../../../runtimes/hermes/import_session.py");

/// The `launch` section of `config/runtimes/hermes/install.json`. Templates may name the
/// install's values, `{data}` (`HERMES_HOME`) and `{locks}` (the gateway's lock folder).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HermesLaunch {
    /// The virtualenv's executables.
    bin: String,
    /// Hermes' command, in `bin`.
    executable: String,
    /// The virtualenv's Python, in `bin` (runs the gate and the import script).
    python: String,
    /// The Hermes source tree (`PYTHONPATH` of the import script).
    source: String,
    /// In front of the search path.
    path: Vec<String>,
    /// Host variables Hermes also keeps.
    pass: Vec<String>,
    env: BTreeMap<String, String>,
    /// The gateway's arguments.
    gateway: Vec<String>,
    /// The profile EVY manages, below `<data>/profiles/`.
    profile: String,
    /// Below `<data>`: where import files are dropped.
    import_dir: String,
    /// In `runtimes/hermes/`: the gateway's lock folder.
    locks: String,
    /// In `logs/`: the gateway's output.
    log: String,
    /// In `runtimes/hermes/`: the running gateway, for cleanup after a crash.
    record: String,
    control_socket: ControlSocket,
}

/// Where a gateway whose `$HERMES_HOME/gateway.sock` would be too long puts its socket instead.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlSocket {
    /// In `HERMES_HOME`: names the socket it used.
    pointer: String,
    /// `<dir_prefix><hash>`: the socket's folder.
    dir_prefix: String,
    socket: String,
    /// Hex characters of the SHA-256 of `HERMES_HOME` in the folder name.
    hash_chars: usize,
    /// A fresh root Hermes makes when the usual folder is taken.
    private_root_prefix: String,
    /// The folders it tries, in order, from these variables...
    dir_variables: Vec<String>,
    /// ...then these.
    fallback_dirs: Vec<PathBuf>,
}

static LAUNCH: LazyLock<HermesLaunch> = LazyLock::new(|| {
    install::launch_section(install::recipe(RuntimeKind::Hermes))
        .expect("packaged Hermes launch section is valid")
});

/// How a start runs Hermes: its gateway, and one ACP process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HermesLaunchSpecs {
    pub gateway: LaunchSpec,
    pub acp: LaunchSpec,
}

/// The running gateway.
#[derive(Debug)]
struct Gateway {
    child: tokio::process::Child,
    /// Its process group, which every ACP process joins.
    group: u32,
}

#[expect(
    missing_debug_implementations,
    reason = "holds the tool endpoint's bearer token, which must not be printed"
)]
pub struct HermesAdapter {
    layout: DataLayout,
    model: ModelSettings,
    lifecycle: HermesLifecycle,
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
    gateway: tokio::sync::Mutex<Option<Gateway>>,
    /// The sink handed to the last `start` or `cleanup`, for `stop` log lines.
    log: std::sync::Mutex<LogSink>,
}

impl HermesAdapter {
    /// Never fails: a missing or broken install shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig) -> Self {
        let layout = config.layout();
        HermesAdapter {
            installer: Installer::new(layout.installs_dir(), &config.settings),
            layout,
            model: config.settings.model().clone(),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.hermes().clone(),
            tools: None,
            groups: config.settings.native_tools(RuntimeKind::Hermes).to_vec(),
            gate: None,
            browser: config.browser.clone(),
            timing: config.settings.tools(),
            gateway: tokio::sync::Mutex::new(None),
            log: std::sync::Mutex::new(LogSink::discard()),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    /// The permission route the gate asks (the engine passes Hermes' adapter credential).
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

    /// Writes the profile and returns how the next start runs the gateway and an ACP process
    /// from the verified install. With a native tool group on, verifies the staged gate first:
    /// only an intact gate is named, adds its toolsets and launches the gateway; otherwise the
    /// plain gateway runs with EVY's tools alone and `log` says why.
    pub fn launch(&self, log: &LogSink) -> Result<HermesLaunchSpecs> {
        self.launch_from(&self.installed()?, log)
    }

    /// The verified install.
    fn installed(&self) -> Result<Installed> {
        self.installer
            .locate(install::packaged(RuntimeKind::Hermes)?)
    }

    fn launch_from(&self, installed: &Installed, log: &LogSink) -> Result<HermesLaunchSpecs> {
        let (groups, browser) = browser::launch_groups(
            RuntimeKind::Hermes,
            &self.groups,
            &self.installer,
            self.browser.as_ref(),
            log,
        );
        let activation = policy::activate(
            &self.layout,
            RuntimeKind::Hermes,
            &groups,
            self.gate.as_ref(),
            self.timing,
            &GateLaunch {
                workspace: self.workspace(),
                program: Some(path_text(&hermes_program(installed)?)?.to_owned()),
                commands: CommandEnvironment::owner(
                    RuntimeKind::Hermes,
                    self.installer.host(),
                    LAUNCH.env.keys(),
                )
                .marked(policy::command_marks(&self.layout, RuntimeKind::Hermes).create()?),
                browser,
            },
            log,
        );
        self.write_files(activation.as_ref())?;
        self.specs(installed, activation.as_ref())
    }

    /// How the gateway and an ACP process run the profile as it is on disk, with no gate: no
    /// profile write and no staging (tests that edit the profile before a start).
    pub fn run_specs(&self) -> Result<HermesLaunchSpecs> {
        self.specs(&self.installed()?, None)
    }

    fn specs(
        &self,
        installed: &Installed,
        activation: Option<&Activation>,
    ) -> Result<HermesLaunchSpecs> {
        let bin = installed.path(&LAUNCH.bin, &[])?;
        let hermes = bin.join(&LAUNCH.executable);
        let mut env = self.environment(installed)?;
        let acp = LaunchSpec {
            program: hermes.clone(),
            args: acp_args(),
            cwd: self.workspace(),
            env: env.clone(),
        };
        let gateway = match activation {
            // `<python> <gate> gateway run`: the gate wraps the dispatch, then runs Hermes' own
            // entry point. Without the gate there is no gated gateway.
            Some(activation) => {
                let (name, value) = activation.env();
                env.push((name.into(), value.into()));
                LaunchSpec {
                    program: bin.join(&LAUNCH.python),
                    args: std::iter::once(activation.policy.source().display().to_string())
                        .chain(LAUNCH.gateway.iter().cloned())
                        .collect(),
                    cwd: self.workspace(),
                    env,
                }
            }
            None => LaunchSpec {
                program: hermes,
                args: LAUNCH.gateway.clone(),
                cwd: self.workspace(),
                env,
            },
        };
        Ok(HermesLaunchSpecs { gateway, acp })
    }

    /// The gateway's and the ACP processes' environment.
    fn environment(
        &self,
        installed: &Installed,
    ) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
        let data = self.layout.hermes_data();
        let locks = self.locks_dir();
        let extra = [("data", path_text(&data)?), ("locks", path_text(&locks)?)];
        installed.environment(
            self.installer.host(),
            &LAUNCH.pass,
            &LAUNCH.path,
            &LAUNCH.env,
            &extra,
        )
    }

    /// `<hermes-data>/profiles/evy/config.yaml`.
    pub fn config_path(&self) -> PathBuf {
        profile_dir(&self.layout.hermes_data()).join(&HERMES_SESSION.layout.config)
    }

    /// The workspace: the processes' working folder and every session's cwd.
    fn workspace(&self) -> PathBuf {
        self.layout.hermes_workspace()
    }

    fn locks_dir(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Hermes)
            .join(&LAUNCH.locks)
    }

    fn record_path(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Hermes)
            .join(&LAUNCH.record)
    }

    fn log(&self) -> LogSink {
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Write the EVY-managed profile config and create Hermes' folders. Overwrites the config
    /// every time, so EVY's settings always win.
    fn write_files(&self, gate: Option<&Activation>) -> Result<()> {
        for dir in [self.workspace(), self.locks_dir()] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let config = profiles::render_hermes(&self.model, self.tools.as_ref(), gate)?;
        if self.tools.is_some() {
            // Holds this launch's tool credential: owner-only.
            write_atomic_private(&self.config_path(), config.as_bytes())
        } else {
            write_atomic(&self.config_path(), config.as_bytes())
        }
    }

    /// One readiness attempt: start `hermes -p evy acp` in the gateway's group and require
    /// `session/list` to answer.
    async fn connect(
        &self,
        spec: &LaunchSpec,
        group: u32,
        log: &LogSink,
    ) -> Result<StartedRuntime> {
        let mut command = spec.command();
        command.process_group(i32::try_from(group).context("a process group out of range")?);
        let (conn, info) = AcpConnection::spawn(command, log.clone(), &self.acp).await?;
        match conn.list_sessions().await {
            Ok(_) => Ok(StartedRuntime { conn, info }),
            Err(e) => {
                conn.shutdown(self.lifecycle.probe_shutdown_grace).await;
                Err(e)
            }
        }
    }

    /// Starts the gateway in its own process group, its output appended to its log, and records
    /// it.
    fn run_gateway(&self, spec: &LaunchSpec, installed: &Installed) -> Result<Gateway> {
        let log_path = self.layout.logs_dir().join(&LAUNCH.log);
        std::fs::create_dir_all(self.layout.logs_dir())
            .with_context(|| format!("creating {}", self.layout.logs_dir().display()))?;
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("opening {}", log_path.display()))?;
        let err = out
            .try_clone()
            .with_context(|| format!("opening {}", log_path.display()))?;
        let child = spec
            .command()
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .with_context(|| format!("starting {}", spec.describe()))?;
        let group = child.id().context("the Hermes gateway exited at once")?;
        ProcessRecord::new(group, path_text(installed.dir())?)
            .and_then(|record| record.write(&self.record_path()))?;
        Ok(Gateway { child, group })
    }

    /// Stops the gateway this adapter started (SIGTERM to its group, the stop timeout, then
    /// SIGKILL), then one a crashed host recorded, and removes what they left behind. A gateway
    /// stopped this way exits with status 1; that is normal.
    async fn stop_gateway(&self) -> Result<()> {
        let gateway = self.gateway.lock().await.take();
        let poll = self.lifecycle.ready_retry;
        if let Some(mut gateway) = gateway {
            let stop_timeout = self.lifecycle.stop_timeout;
            let stop = process::stop_group(gateway.group, stop_timeout, poll);
            tokio::pin!(stop);
            // An exited child can keep its process group visible until we reap it.
            tokio::select! {
                biased;
                _ = &mut stop => {
                    let _ = tokio::time::timeout(stop_timeout, gateway.child.wait()).await;
                }
                _ = gateway.child.wait() => {
                    stop.await;
                }
            }
        }
        process::end_recorded(
            &self.record_path(),
            self.lifecycle.stop_timeout,
            self.lifecycle.exec_settle,
            poll,
        )
        .await?;
        self.remove_socket_leftovers();
        // What the commands of that launch left running (a background command).
        policy::command_marks(&self.layout, RuntimeKind::Hermes)
            .end_logged(
                self.lifecycle.stop_timeout,
                poll,
                &self.log(),
                RuntimeKind::Hermes.as_str(),
            )
            .await
    }

    /// Removes the control-socket folders a stopped gateway of this data folder left in a
    /// temporary folder: the one its pointer names, and the ones its `HERMES_HOME` hashes to.
    /// Only folders of the current user that hold nothing but the socket are removed.
    fn remove_socket_leftovers(&self) {
        let socket = &LAUNCH.control_socket;
        let data = self.layout.hermes_data();
        let homes = [data.clone(), profile_dir(&data)];
        let names: Vec<String> = homes
            .iter()
            .map(|home| {
                format!(
                    "{}{}",
                    socket.dir_prefix,
                    socket_hash(home, socket.hash_chars)
                )
            })
            .collect();
        let mut dirs: Vec<PathBuf> = Vec::new();
        for (home, name) in homes.iter().zip(&names) {
            let pointer = home.join(&socket.pointer);
            if let Ok(text) = std::fs::read_to_string(&pointer)
                && let Some(parent) = Path::new(text.trim()).parent()
            {
                dirs.push(parent.to_path_buf());
            }
            let _ = std::fs::remove_file(&pointer);
            let roots = socket
                .dir_variables
                .iter()
                .filter_map(|variable| self.host_variable(variable))
                .map(PathBuf::from)
                .chain(socket.fallback_dirs.iter().cloned());
            dirs.extend(roots.map(|root| root.join(name)));
        }
        for dir in dirs {
            let named = dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| names.iter().any(|name| name == n));
            if named && owned_by_us(&dir) {
                let _ = std::fs::remove_file(dir.join(&socket.socket));
                if std::fs::remove_dir(&dir).is_ok()
                    && let Some(root) = dir.parent()
                    && root
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&socket.private_root_prefix))
                {
                    let _ = std::fs::remove_dir(root);
                }
            }
        }
    }

    /// A host variable the children inherit.
    fn host_variable(&self, name: &str) -> Option<std::ffi::OsString> {
        self.installer
            .host()
            .child(&[], &[], &[])
            .ok()?
            .into_iter()
            .find_map(|(k, v)| (k == name).then_some(v))
    }
}

/// The folder-name hash Hermes gives `home`'s control socket.
fn socket_hash(home: &Path, chars: usize) -> String {
    let resolved = std::fs::canonicalize(home)
        .or_else(|_| std::path::absolute(home))
        .unwrap_or_else(|_| home.to_path_buf());
    let digest = HEXLOWER.encode(&Sha256::digest(resolved.to_string_lossy().as_bytes()));
    digest.chars().take(chars).collect()
}

/// `path` is a real folder (not a link) of the current user.
#[expect(unsafe_code, reason = "libc::getuid FFI call")]
fn owned_by_us(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid)
}

/// Hermes' command in `installed`.
fn hermes_program(installed: &Installed) -> Result<PathBuf> {
    Ok(installed.path(&LAUNCH.bin, &[])?.join(&LAUNCH.executable))
}

/// `hermes -p evy acp` after the program.
fn acp_args() -> Vec<String> {
    HERMES_SESSION
        .acp_command
        .iter()
        .skip(1)
        .map(|arg| fill(arg, &[("profile", &LAUNCH.profile)]))
        .collect()
}

/// `start`'s readiness loop: runs `probe` until it succeeds, one attempt at a time and `retry`
/// after the last one ended, until `timeout` after `started`. The attempt still running at
/// that deadline is cut short, and no attempt starts that could not get `retry` before it.
/// After each failed attempt `stopped` says why waiting longer is pointless (the gateway
/// exited), if it is. On tokio's clock.
async fn until_ready<T, Probe, Stopped>(
    started: Instant,
    timeout: Duration,
    retry: Duration,
    log: &LogSink,
    mut probe: impl FnMut() -> Probe,
    mut stopped: impl FnMut() -> Stopped,
) -> Result<T>
where
    Probe: Future<Output = Result<T>>,
    Stopped: Future<Output = Option<anyhow::Error>>,
{
    let deadline = started + timeout;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let error = match tokio::time::timeout(remaining, probe()).await {
            Ok(Ok(ready)) => {
                log.info(
                    RuntimeKind::Hermes.as_str(),
                    format!(
                        "Hermes ready in {} ms ({attempts} attempt{})",
                        started.elapsed().as_millis(),
                        if attempts == 1 { "" } else { "s" }
                    ),
                );
                return Ok(ready);
            }
            Ok(Err(e)) => e,
            Err(_) => anyhow!("timed out"),
        };
        if let Some(why) = stopped().await {
            return Err(why);
        }
        if Instant::now() + retry >= deadline {
            bail!(
                "Hermes did not become ready within {}s ({attempts} attempts): {error:#}",
                timeout.as_secs()
            );
        }
        log.debug(
            RuntimeKind::Hermes.as_str(),
            format!("ACP not ready yet (attempt {attempts}): {error:#}"),
        );
        tokio::time::sleep(retry).await;
    }
}

#[async_trait]
impl RuntimeAdapter for HermesAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Hermes
    }

    fn describe(&self) -> RuntimeDescription {
        let plan = install::packaged(RuntimeKind::Hermes).ok();
        let dir = plan.map(|plan| plan.dir(self.installer.installs()));
        // What the next start runs, from the install as it would be (nothing is checked or written).
        let command = plan
            .zip(dir.as_ref())
            .and_then(|(plan, dir)| Installed::unchecked(plan, dir))
            .and_then(|installed| self.specs(&installed, None).ok());
        RuntimeDescription {
            kind: RuntimeKind::Hermes,
            install: dir.map_or_default(|d| d.display().to_string()),
            command: command.map_or_default(|specs| specs.gateway.describe()),
            session_cwd: self.workspace().display().to_string(),
            versions: plan
                .and_then(|plan| plan.versions().ok())
                .unwrap_or_default(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking the Hermes install…");
        self.installer
            .ensure(install::packaged(RuntimeKind::Hermes)?, progress)
            .await?;
        // A failure shows at `start`, which then leaves the browser tools out and logs why.
        let _ = browser::ensure(
            &self.groups,
            &self.installer,
            self.browser.as_ref(),
            progress,
        )
        .await;
        progress.report("writing Hermes config…");
        if !self.groups.is_empty() && self.gate.is_some() {
            // A failure here shows at `start`, which then runs without native tools and logs why.
            let _ = policy::stage(&self.layout, RuntimeKind::Hermes);
        }
        self.write_files(None)
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log.clone();
        // A supervised restart can find the gateway still running a turn (only the ACP process
        // died): stop it gracefully so it releases its session locks.
        self.stop_gateway().await?;
        // Verified before anything runs from it.
        let installed = self.installed()?;
        // `prepare` normally wrote these already; rewriting drops anything the last run saved
        // (such as a command exception) and checks the gate again.
        let specs = self.launch_from(&installed, &log)?;
        let started = Instant::now();
        let gateway = self.run_gateway(&specs.gateway, &installed)?;
        let group = gateway.group;
        *self.gateway.lock().await = Some(gateway);
        log.info(
            RuntimeKind::Hermes.as_str(),
            format!("started the Hermes gateway (process {group}); waiting for ACP"),
        );

        let ready = until_ready(
            started,
            self.lifecycle.ready_timeout,
            self.lifecycle.ready_retry,
            &log,
            || self.connect(&specs.acp, group, &log),
            || async {
                let status = self
                    .gateway
                    .lock()
                    .await
                    .as_mut()?
                    .child
                    .try_wait()
                    .ok()
                    .flatten()?;
                Some(anyhow!(
                    "the Hermes gateway stopped ({status}) before it was ready; its output is in {}",
                    self.layout.logs_dir().join(&LAUNCH.log).display()
                ))
            },
        )
        .await;
        if ready.is_err() {
            // Leave nothing half-started behind.
            let _ = self.stop_gateway().await;
        }
        ready
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        self.import_with(&self.installed()?, session_id, turns)
            .await
    }

    async fn discard_session(&self, _conn: &AcpConnection, _session_id: &str) {
        // Old imports stay in the profile; Hermes has no cheap per-session delete over ACP.
    }

    async fn stop(&self) -> Result<()> {
        self.stop_gateway().await
    }

    async fn cleanup(&self, log: LogSink) -> Result<()> {
        *self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = log;
        self.stop_gateway().await
    }
}

impl HermesAdapter {
    /// `import_history` from a given install. The staging file (a full copy of the chat) is
    /// removed when this returns or is dropped, e.g. when quitting aborts a slow import.
    async fn import_with(
        &self,
        installed: &Installed,
        session_id: &str,
        turns: &[HistoryTurn],
    ) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported Hermes session id {session_id:?}"
        );
        let file = self.import_file(session_id);
        let spec = import_spec(session_id, path_text(&self.workspace())?, turns);
        let bytes = serde_json::to_vec(&spec).context("encoding the Hermes import")?;
        write_atomic(&file, &bytes)?;
        let _staged = RemoveOnDrop(file.clone());

        let launch = self.import_launch(installed, &file)?;
        let mut child = launch
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", launch.describe()))?;
        let mut stdin = child
            .stdin
            .take()
            .context("the import's stdin is missing")?;
        let run = async {
            // A script that stops reading early still reports through its exit status.
            let _ = stdin.write_all(IMPORT_SCRIPT.as_bytes()).await;
            drop(stdin);
            child.wait_with_output().await
        };
        let output = tokio::time::timeout(self.lifecycle.import_timeout, run)
            .await
            .map_err(|_elapsed| {
                anyhow!(
                    "the Hermes import of session {session_id} took longer than {:?}",
                    self.lifecycle.import_timeout
                )
            })?
            .with_context(|| format!("running the Hermes import of session {session_id}"))?;
        ensure!(
            output.status.success(),
            "Hermes import of session {session_id} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }

    /// `<python> - <import file>` with the profile's `HERMES_HOME` and the Hermes source on
    /// `PYTHONPATH`; the script comes on stdin.
    fn import_launch(&self, installed: &Installed, file: &Path) -> Result<LaunchSpec> {
        let bin = installed.path(&LAUNCH.bin, &[])?;
        let mut env = self.environment(installed)?;
        let env_names = &HERMES_SESSION.environment;
        env.retain(|(k, _)| *k != *env_names.home && *k != *env_names.python_path);
        env.push((
            env_names.home.clone().into(),
            profile_dir(&self.layout.hermes_data()).into(),
        ));
        env.push((
            env_names.python_path.clone().into(),
            installed.path(&LAUNCH.source, &[])?.into(),
        ));
        Ok(LaunchSpec {
            program: bin.join(&LAUNCH.python),
            args: vec![
                HERMES_SESSION.stdin_script.clone(),
                file.display().to_string(),
            ],
            cwd: self.workspace(),
            env,
        })
    }

    /// `<hermes-data>/evy-import/<session_id>.json`.
    fn import_file(&self, session_id: &str) -> PathBuf {
        self.layout
            .hermes_data()
            .join(&LAUNCH.import_dir)
            .join(import_file_name(session_id))
    }
}

/// Removes the file when dropped.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn profile_dir(hermes_data: &Path) -> PathBuf {
    hermes_data
        .join(&HERMES_SESSION.layout.profiles_dir)
        .join(&LAUNCH.profile)
}

/// `<session_id>.json`: the import file of a session.
fn import_file_name(session_id: &str) -> String {
    format!("{session_id}.{}", HERMES_SESSION.layout.import_extension)
}

/// The import script's input: one user and one assistant message per turn, in order, and the
/// gateway call that imports them (`import` in `config/contracts/hermes-session.json`). `cwd` is
/// the workspace the session belongs to.
fn import_spec(session_id: &str, cwd: &str, turns: &[HistoryTurn]) -> Value {
    let roles = &SESSIONS.roles;
    let messages: Vec<Value> = turns
        .iter()
        .flat_map(|t| {
            let ts = t.completed_at_ms as f64 / 1000.0;
            [
                (&roles.user, &t.user_text),
                (&roles.assistant, &t.assistant_text),
            ]
            .map(|(role, content)| {
                json!({
                    "role": role,
                    "content": content,
                    "message_uid": message_uid(&t.turn_id, role),
                    "timestamp": ts,
                })
            })
        })
        .collect();
    json!({
        "session_id": session_id,
        "cwd": cwd,
        "source": HERMES_SESSION.source,
        "turns": messages,
        "import": HERMES_SESSION.import,
    })
}

/// A Hermes-shaped message uid derived from the canonical turn id and the role, so the same turn
/// always imports with the same uids (`message_uid` in `config/contracts/hermes-session.json`).
fn message_uid(turn_id: &str, role: &str) -> String {
    HERMES_SESSION
        .message_uid
        .derive(&[("turn_id", turn_id), ("role", role)])
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::ffi::OsString;
    use std::sync::LazyLock;

    use super::*;
    use crate::timing::TIMING;

    /// `config/fixtures/host/hermes.json`. `{install}` and `{seen}` are filled in by the tests.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        host: HostFixture,
        config_path: String,
        config_file: String,
        workspace_dir: String,
        stale_config: String,
        /// Octal permission bits of the owner-only config.
        private_mode: String,
        import_spec: ImportSpecFixture,
        message_uids: MessageUids,
        staging: Staging,
        session_ids: SessionIds,
        description: Description,
        launch: LaunchCase,
        fake_bin: FakeBin,
        readiness: Readiness,
        sockets: Sockets,
        not_ready: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostFixture {
        name: String,
        data_dir: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ImportSpecFixture {
        session_id: String,
        empty_session_id: String,
        turns: Vec<HistoryTurn>,
        cwd: String,
        source: String,
        roles: Vec<String>,
        /// Float epoch seconds of the first messages.
        timestamps: Vec<f64>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MessageUids {
        session_ids: [String; 2],
        turns: Vec<HistoryTurn>,
        hex_chars: usize,
    }

    /// Fake import scripts, run as the install's Python (`$1` is `-`, `$2` the import file).
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Staging {
        turn: HistoryTurn,
        recalled: String,
        seen_file: String,
        ok_session_id: String,
        ok_script: String,
        fail_session_id: String,
        fail_script: String,
        fail_stderr: String,
        slow_session_id: String,
        slow_script: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SessionIds {
        valid: Vec<String>,
        invalid: Vec<String>,
        /// Repeated up to (and past) the length limit.
        filler: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Description {
        installs: String,
        workspace: String,
        command_tail: String,
        versions: BTreeMap<String, String>,
    }

    /// The launch of a seeded install; `{install}` is its folder, other paths are below the
    /// data folder.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LaunchCase {
        host_env: BTreeMap<String, String>,
        /// The host variable Hermes keeps (its real home).
        kept_home: String,
        absent: Vec<String>,
        home_variable: String,
        data: String,
        lock_variable: String,
        locks: String,
        fixed: BTreeMap<String, String>,
        bin: String,
        source: String,
        gateway_args: Vec<String>,
    }

    /// A fake `hermes`: the gateway waits for SIGTERM (and exits 1, as Hermes does); anything
    /// else is a readiness probe that never answers ACP and runs until it is stopped.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FakeBin {
        shell: String,
        gateway: String,
        probe: String,
        mode: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Readiness {
        #[serde(
            rename = "poll_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        poll: Duration,
        #[serde(
            rename = "startup_timeout_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        startup_timeout: Duration,
        #[serde(
            rename = "stop_timeout_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        stop_timeout: Duration,
        /// What precedes the gateway's process group in the line announcing it.
        announced: String,
        /// What a failing fake probe says.
        probe_error: String,
        never_ready: Vec<NeverReady>,
        /// The attempt on which a fake probe succeeds.
        ready_on: usize,
        /// The attempt after which the fake gateway has stopped, and why.
        stopped_on: usize,
        stopped_error: String,
    }

    /// The readiness loop with a probe that fails after running `probe_ms` every time.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NeverReady {
        #[serde(
            rename = "probe_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        probe: Duration,
        attempts: usize,
        /// When the loop gives up, after it started.
        #[serde(
            rename = "returned_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        returned: Duration,
        error: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Sockets {
        leftover: String,
        decoy: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/hermes.json")).unwrap()
    });

    fn adapter(root: &Path) -> HermesAdapter {
        HermesAdapter::new(&HostConfig::new(&FX.host.name, root))
    }

    fn fixture_root() -> &'static Path {
        Path::new(&FX.host.data_dir)
    }

    /// An adapter below `root` whose host has the fixture's environment (plus `extra` and the
    /// real `PATH`), on `settings`.
    fn hosted(
        root: &Path,
        settings: crate::config::Settings,
        extra: &[(&str, &Path)],
    ) -> HermesAdapter {
        let mut vars: Vec<(OsString, OsString)> = FX
            .launch
            .host_env
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        vars.extend(std::env::var_os("PATH").map(|p| ("PATH".into(), p)));
        vars.extend(extra.iter().map(|(k, v)| (k.into(), v.into())));
        let config = HostConfig::new(&FX.host.name, root).with_settings(settings);
        let installer = Installer::new(config.layout().installs_dir(), &config.settings)
            .with_host(install::HostEnvironment::from_vars(vars));
        HermesAdapter::new(&config).with_installer(installer)
    }

    /// A seeded install whose `hermes` and `python` are the given shell scripts.
    fn seeded(a: &HermesAdapter, hermes: &str, python: &str) -> Installed {
        use std::os::unix::fs::PermissionsExt as _;
        let installed = a
            .installer
            .seed(install::packaged(RuntimeKind::Hermes).unwrap());
        let bin = installed.path(&LAUNCH.bin, &[]).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let mode = u32::from_str_radix(&FX.fake_bin.mode, 8).unwrap();
        for (name, script) in [(&LAUNCH.executable, hermes), (&LAUNCH.python, python)] {
            let path = bin.join(name);
            std::fs::write(&path, format!("{}{script}", FX.fake_bin.shell)).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        installed
    }

    fn at(template: &str, installed: &Installed) -> PathBuf {
        PathBuf::from(fill(
            template,
            &[("install", installed.dir().to_str().unwrap())],
        ))
    }

    #[test]
    fn names_and_description() {
        let d = &FX.description;
        let a = adapter(fixture_root());
        let desc = a.describe();
        assert_eq!(desc.kind, RuntimeKind::Hermes);
        assert_eq!(
            Path::new(&desc.session_cwd),
            fixture_root().join(&d.workspace)
        );
        assert!(Path::new(&desc.install).starts_with(fixture_root().join(&d.installs)));
        assert!(desc.command.ends_with(&d.command_tail), "{}", desc.command);
        assert_eq!(desc.versions, d.versions);
        assert_eq!(a.config_path(), Path::new(&FX.config_path));
    }

    #[test]
    fn write_files_adds_the_tool_server_to_an_owner_only_config() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let endpoint = ToolEndpoint::fixture();
        let a = adapter(tmp.path()).with_tools(endpoint.clone());
        a.write_files(None).unwrap();
        let yaml = std::fs::read_to_string(a.config_path()).unwrap();
        assert_eq!(
            yaml,
            profiles::render_hermes(&a.model, Some(&endpoint), None).unwrap()
        );
        let mode = a.config_path().metadata().unwrap().permissions().mode();
        let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
        assert_eq!(mode & 0o777, private);
        // A new launch's credential replaces the previous one.
        let rotated = ToolEndpoint::rotated_fixture();
        let a = adapter(tmp.path()).with_tools(rotated.clone());
        a.write_files(None).unwrap();
        let yaml = std::fs::read_to_string(a.config_path()).unwrap();
        assert!(!yaml.contains(&endpoint.authorization()));
        assert!(yaml.contains(&rotated.authorization()));
    }

    #[test]
    fn write_files_creates_folders_and_overwrites_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let expected = profiles::render_hermes(&a.model, None, None).unwrap();
        a.write_files(None).unwrap();
        assert!(tmp.path().join(&FX.workspace_dir).is_dir());
        assert!(tmp.path().join(&FX.launch.locks).is_dir());
        assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
        std::fs::write(a.config_path(), &FX.stale_config).unwrap();
        a.write_files(None).unwrap();
        assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
        // No temp file left behind.
        let names: Vec<_> = std::fs::read_dir(a.config_path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![FX.config_file.clone()]);
    }

    #[test]
    fn import_spec_alternates_roles_in_order() {
        let f = &FX.import_spec;
        let spec = import_spec(&f.session_id, &f.cwd, &f.turns);
        assert_eq!(spec["session_id"], f.session_id.as_str());
        assert_eq!(spec["cwd"], f.cwd.as_str());
        assert_eq!(spec["source"], f.source.as_str());
        let msgs = spec["turns"].as_array().unwrap();
        assert_eq!(msgs.len(), 2 * f.turns.len());
        let roles: Vec<_> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, f.roles);
        let contents: Vec<_> = msgs
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        let texts: Vec<&str> = f
            .turns
            .iter()
            .flat_map(|t| [t.user_text.as_str(), t.assistant_text.as_str()])
            .collect();
        assert_eq!(contents, texts);
        // Float epoch seconds from the turn's completion time.
        for (msg, want) in msgs.iter().zip(&f.timestamps) {
            assert_eq!(msg["timestamp"].as_f64().unwrap(), *want);
        }
        assert!(
            import_spec(&f.empty_session_id, &f.cwd, &[])["turns"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    /// A turn that used tools reaches Hermes as two text messages: the tool record is in the
    /// request and the assistant message is the reply alone.
    #[test]
    fn tool_calls_stay_out_of_the_assistant_message() {
        let f = crate::runtime::tests::tool_history();
        let turns = [HistoryTurn::from(f.turn.clone())];
        let spec = import_spec(&f.session_id, &f.cwd, &turns);
        let sent: Vec<(&str, &str)> = (spec["turns"].as_array().unwrap().iter())
            .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
            .collect();
        assert_eq!(
            sent,
            [
                (SESSIONS.roles.user.as_str(), f.user_text.as_str()),
                (
                    SESSIONS.roles.assistant.as_str(),
                    f.turn.assistant_text.as_str()
                ),
            ]
        );
    }

    #[test]
    fn message_uids_are_deterministic_unique_and_hermes_shaped() {
        let f = &FX.message_uids;
        let turns = &f.turns;
        let cwd = &FX.import_spec.cwd;
        let first = import_spec(&f.session_ids[0], cwd, turns);
        let second = import_spec(&f.session_ids[1], cwd, turns);
        let uids = |spec: &Value| -> Vec<String> {
            spec["turns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["message_uid"].as_str().unwrap().to_string())
                .collect()
        };
        // Same turns → same uids, whatever the session id.
        assert_eq!(uids(&first), uids(&second));
        let mut unique = uids(&first);
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 2 * turns.len());
        for uid in uids(&first) {
            assert_eq!(uid.len(), f.hex_chars);
            assert!(
                uid.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
        }
        let roles = &FX.import_spec.roles;
        let t1 = &turns[0].turn_id;
        assert_eq!(uids(&first)[0], message_uid(t1, &roles[0]));
        assert_ne!(message_uid(t1, &roles[0]), message_uid(t1, &roles[1]));
    }

    /// The gateway and ACP processes run from the install with `HERMES_HOME` and the gateway's
    /// lock folder in the data folder, keep the real home, and get nothing else of the owner's
    /// Hermes or Python setup.
    #[test]
    fn the_launch_keeps_hermes_in_the_data_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let l = &FX.launch;
        let a = hosted(tmp.path(), crate::config::Settings::defaults(), &[]);
        let installed = seeded(&a, "", "");
        let specs = a.launch_from(&installed, &LogSink::discard()).unwrap();
        let bin = at(&l.bin, &installed);
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.executable));
        assert_eq!(specs.gateway.args, l.gateway_args);
        assert_eq!(specs.acp.program, bin.join(&LAUNCH.executable));
        assert_eq!(specs.acp.args, acp_args());
        for spec in [&specs.gateway, &specs.acp] {
            assert_eq!(spec.cwd, tmp.path().join(&FX.workspace_dir));
            let value = |name: &str| spec.env_value(name).map(PathBuf::from);
            assert_eq!(value(&l.home_variable), Some(tmp.path().join(&l.data)));
            assert_eq!(value(&l.lock_variable), Some(tmp.path().join(&l.locks)));
            assert_eq!(
                value(&l.kept_home),
                l.host_env.get(&l.kept_home).map(PathBuf::from)
            );
            for name in &l.absent {
                assert_eq!(value(name), None, "{name}");
            }
            for (name, want) in &l.fixed {
                assert_eq!(value(name), Some(PathBuf::from(want)), "{name}");
            }
            let path = spec.env_value("PATH").unwrap();
            assert_eq!(std::env::split_paths(path).next(), Some(bin.clone()));
        }
        // The import: the install's Python against the profile, the Hermes source importable.
        let file = a.import_file(&FX.import_spec.session_id);
        let import = a.import_launch(&installed, &file).unwrap();
        assert_eq!(import.program, bin.join(&LAUNCH.python));
        assert_eq!(
            import.args,
            [
                HERMES_SESSION.stdin_script.clone(),
                file.display().to_string()
            ]
        );
        let value = |name: &str| import.env_value(name).map(PathBuf::from);
        assert_eq!(
            value(&HERMES_SESSION.environment.home),
            Some(profile_dir(&tmp.path().join(&l.data)))
        );
        assert_eq!(
            value(&HERMES_SESSION.environment.python_path),
            Some(at(&l.source, &installed))
        );
    }

    /// The staging file is removed after the import, and also when the import is dropped
    /// mid-way (quitting aborts it).
    #[tokio::test]
    async fn the_staging_file_never_outlives_the_import() {
        let f = &FX.staging;
        let tmp = tempfile::tempdir().unwrap();
        let turns = [f.turn.clone()];
        let seen = tmp.path().join(&f.seen_file);
        let seen_path = seen.display().to_string();
        let ok = fill(&f.ok_script, &[("seen", &seen_path)]);
        for (session_id, script) in [
            (&f.ok_session_id, ok.as_str()),
            (&f.fail_session_id, f.fail_script.as_str()),
            (&f.slow_session_id, f.slow_script.as_str()),
        ] {
            let root = tmp.path().join(session_id);
            let a = hosted(&root, crate::config::Settings::defaults(), &[]);
            let installed = seeded(&a, "", script);
            a.write_files(None).unwrap();
            let staging = a.import_file(session_id);
            let mut import = Box::pin(a.import_with(&installed, session_id, &turns));
            if *session_id == f.ok_session_id {
                import.await.unwrap();
                assert!(
                    std::fs::read_to_string(&seen)
                        .unwrap()
                        .contains(&f.recalled)
                );
            } else if *session_id == f.fail_session_id {
                let err = import.await.unwrap_err();
                assert!(err.to_string().contains(&f.fail_stderr), "{err:#}");
            } else {
                tokio::select! {
                    _ = &mut import => panic!("the stalled import finished"),
                    () = async {
                        while !staging.exists() {
                            tokio::time::sleep(TIMING.poll()).await;
                        }
                    } => {}
                }
                tokio::time::sleep(TIMING.settle()).await;
                assert!(staging.exists(), "staged while the import runs");
                drop(import);
            }
            assert!(!staging.exists(), "{session_id}");
        }
    }

    /// `start`'s readiness loop, on tokio's paused clock: probes run one at a time, each a poll
    /// after the last one ended, as many as the startup timeout allows; the attempt still
    /// running at the deadline is cut short, and the error counts every attempt. A probe that
    /// succeeds stops the loop there, and so does a gateway that stopped.
    #[tokio::test(start_paused = true)]
    async fn readiness_probes_are_sequential_and_a_poll_apart() {
        let r = &FX.readiness;
        let log = LogSink::discard();
        let failed = || anyhow!(r.probe_error.clone());
        for case in &r.never_ready {
            let started = Instant::now();
            // When each attempt started and, if it ran to its end, ended.
            let (starts, ends) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
            let (starts_ref, ends_ref) = (&starts, &ends);
            let result: Result<()> = until_ready(
                started,
                r.startup_timeout,
                r.poll,
                &log,
                move || async move {
                    starts_ref.borrow_mut().push(started.elapsed());
                    tokio::time::sleep(case.probe).await;
                    ends_ref.borrow_mut().push(started.elapsed());
                    Err(failed())
                },
                || async { None },
            )
            .await;
            let returned = started.elapsed();
            let (starts, ends) = (starts.into_inner(), ends.into_inner());
            let err = format!("{:#}", result.unwrap_err());
            assert_eq!(err, case.error);
            assert_eq!(returned, case.returned, "{err}");
            assert_eq!(starts.len(), case.attempts, "{err}");
            assert_eq!(
                starts.first(),
                Some(&Duration::ZERO),
                "the first probe starts at once"
            );
            // Only an attempt the deadline cut short has no end.
            let cut_short = usize::from(returned == r.startup_timeout);
            assert_eq!(ends.len() + cut_short, starts.len(), "{err}");
            for (start, end) in starts.iter().zip(&ends) {
                assert_eq!(
                    end.checked_sub(*start),
                    Some(case.probe),
                    "a probe ran its full length"
                );
            }
            for (end, next) in ends.iter().zip(starts.iter().skip(1)) {
                let gap = next.checked_sub(*end).expect("probes overlapped");
                assert_eq!(gap, r.poll, "{starts:?} {ends:?}");
            }
        }

        // A probe that succeeds stops the loop on that attempt.
        let calls = Cell::new(0);
        let calls_ref = &calls;
        let ready = until_ready(
            Instant::now(),
            r.startup_timeout,
            r.poll,
            &log,
            move || async move {
                calls_ref.set(calls_ref.get() + 1);
                if calls_ref.get() == r.ready_on {
                    Ok(calls_ref.get())
                } else {
                    Err(failed())
                }
            },
            || async { None },
        )
        .await
        .unwrap();
        assert_eq!((ready, calls.get()), (r.ready_on, r.ready_on));

        // A stopped gateway ends the loop after the attempt that found it, with its reason.
        let calls = Cell::new(0);
        let calls_ref = &calls;
        let result: Result<()> = until_ready(
            Instant::now(),
            r.startup_timeout,
            r.poll,
            &log,
            move || async move {
                calls_ref.set(calls_ref.get() + 1);
                Err(failed())
            },
            move || async move {
                (calls_ref.get() == r.stopped_on).then(|| anyhow!(r.stopped_error.clone()))
            },
        )
        .await;
        assert_eq!(format!("{:#}", result.unwrap_err()), r.stopped_error);
        assert_eq!(calls.get(), r.stopped_on);
    }

    /// A start whose probe never answers fails with the readiness error and leaves nothing
    /// running: the gateway, the probe the deadline cut short (in the gateway's group) and the
    /// gateway's record are gone. Real processes; the loop's timing is checked on a paused
    /// clock by `readiness_probes_are_sequential_and_a_poll_apart`.
    #[tokio::test]
    async fn readiness_failure_leaves_nothing_running() {
        let r = &FX.readiness;
        let settings = crate::config::Settings::defaults_with(|o| {
            o.timing.poll = r.poll;
            o.timing.startup_timeout = r.startup_timeout;
            o.timing.bounded_wait = r.stop_timeout;
        })
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let a = hosted(tmp.path(), settings, &[]);
        assert_eq!(a.lifecycle.ready_retry, r.poll);
        assert_eq!(a.lifecycle.ready_timeout, r.startup_timeout);
        seeded(
            &a,
            &format!("{}{}", FX.fake_bin.gateway, FX.fake_bin.probe),
            "",
        );

        let (log, mut lines) = LogSink::channel();
        let result = a.start(log).await;
        // The gateway's process group, as the start announced it.
        let group: u32 = std::iter::from_fn(|| lines.try_recv().ok())
            .find_map(|line| {
                let (_, rest) = line.message.split_once(&r.announced)?;
                rest.split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse()
                    .ok()
            })
            .expect("the start announced its gateway");
        let _group = KillsGroup(group);
        let err = match result {
            Ok(_) => panic!("a probe that never answers became ready"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains(&FX.not_ready), "{err}");
        assert!(a.gateway.lock().await.is_none());
        assert!(!a.record_path().exists(), "the gateway's record is gone");
        assert!(
            !process::group_alive(group),
            "the gateway and its probe are gone"
        );
    }

    /// Kills process group `0` when dropped, so a failed test leaves nothing running.
    struct KillsGroup(u32);

    impl Drop for KillsGroup {
        fn drop(&mut self) {
            process::signal_group(self.0, libc::SIGKILL);
        }
    }

    /// A gateway a crashed host left running is ended by the next host's cleanup, and the
    /// control-socket folder it left in a temporary folder is removed; another folder of the
    /// same shape is not.
    #[tokio::test]
    async fn cleanup_ends_a_gateway_left_by_a_crashed_host() {
        let tmp = tempfile::tempdir().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let root = tmp.path().join(&FX.host.name);
        let crashed = hosted(
            &root,
            crate::config::Settings::defaults(),
            &[("TMPDIR", temporary.path())],
        );
        let installed = seeded(&crashed, &FX.fake_bin.gateway, "");
        let specs = crashed
            .launch_from(&installed, &LogSink::discard())
            .unwrap();
        let mut gateway = crashed.run_gateway(&specs.gateway, &installed).unwrap();
        let group = gateway.group;
        let _gateway = KillsGroup(group);
        tokio::spawn(async move {
            let _ = gateway.child.wait().await;
        });
        // What the gateway leaves when its socket path is too long.
        let socket = &LAUNCH.control_socket;
        let data = crashed.layout.hermes_data();
        let leftover = temporary.path().join(format!(
            "{}{}",
            socket.dir_prefix,
            socket_hash(&data, socket.hash_chars)
        ));
        std::fs::create_dir_all(&leftover).unwrap();
        std::fs::write(leftover.join(&FX.sockets.leftover), "").unwrap();
        let decoy = temporary.path().join(&FX.sockets.decoy);
        std::fs::create_dir_all(&decoy).unwrap();
        drop(crashed);

        let next = hosted(
            &root,
            crate::config::Settings::defaults(),
            &[("TMPDIR", temporary.path())],
        );
        assert!(process::group_alive(group));
        next.cleanup(LogSink::discard()).await.unwrap();
        assert!(!process::group_alive(group), "the gateway was ended");
        assert!(!next.record_path().exists());
        assert!(!leftover.exists(), "the socket folder was removed");
        assert!(decoy.exists(), "another folder was left alone");
    }

    #[test]
    fn session_ids_are_checked() {
        let ids = &FX.session_ids;
        let max = adapter(fixture_root()).lifecycle.session_id_bytes;
        let at_limit = ids.filler.repeat(max);
        for ok in ids.valid.iter().chain([&at_limit]) {
            assert!(valid_session_id(ok, max), "{ok:?}");
        }
        let too_long = ids.filler.repeat(max + 1);
        for bad in ids.invalid.iter().chain([&too_long]) {
            assert!(!valid_session_id(bad, max), "{bad:?}");
        }
    }

    fn golden() -> Value {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/compat/hermes_session.json"
        ))
        .unwrap()
    }

    /// The history Hermes imports and the uids it keys messages by, as recorded at the starting
    /// revision (`config/fixtures/host/compat/hermes_session.json`). The gateway call now
    /// travels in the import file under `import`, and the cwd is the caller's (the workspace);
    /// everything else is unchanged.
    #[test]
    fn import_matches_the_recorded_payload() {
        let golden = golden();
        let inputs = &golden["inputs"];
        let turns: Vec<HistoryTurn> = serde_json::from_value(inputs["turns"].clone()).unwrap();
        let cwd = golden["import_spec"]["cwd"].as_str().unwrap();
        let mut spec = import_spec(inputs["session_id"].as_str().unwrap(), cwd, &turns);
        let call = spec.as_object_mut().unwrap().remove("import").unwrap();
        assert_eq!(spec, golden["import_spec"]);
        let recorded = &golden["import_script"]["gateway_call"];
        assert_eq!(call["method"], recorded["verb"]);
        assert_eq!(call["operation"], recorded["operation"]);
        assert_eq!(call["expected_revision"], recorded["expected_revision"]);
        for case in golden["message_uid"]["cases"].as_array().unwrap() {
            let uid = message_uid(
                case["turn_id"].as_str().unwrap(),
                case["role"].as_str().unwrap(),
            );
            assert_eq!(uid, case["output"]);
        }
    }

    /// The commands are the recorded ones, run from the install: the same
    /// ACP arguments, the same import interpreter, script argument and environment names; the
    /// import file is now the script's argument.
    #[test]
    fn launches_match_the_recorded_commands() {
        let golden = golden();
        let tmp = tempfile::tempdir().unwrap();
        let a = hosted(tmp.path(), crate::config::Settings::defaults(), &[]);
        let installed = seeded(&a, "", "");
        let specs = a.launch_from(&installed, &LogSink::discard()).unwrap();
        let recorded_acp: Vec<String> =
            serde_json::from_value(golden["acp_exec_spec"]["argv"].clone()).unwrap();
        assert_eq!(
            specs.acp.program.file_name().unwrap().to_str(),
            Some(recorded_acp[0].as_str())
        );
        assert_eq!(specs.acp.args, recorded_acp[1..]);

        let recorded = &golden["import_exec_spec"];
        let session_id = golden["inputs"]["session_id"].as_str().unwrap();
        let file = a.import_file(session_id);
        let import = a.import_launch(&installed, &file).unwrap();
        let argv: Vec<String> = serde_json::from_value(recorded["argv"].clone()).unwrap();
        assert_eq!(Path::new(&argv[0]).file_name(), import.program.file_name());
        assert_eq!(import.args[0], argv[1]);
        assert_eq!(
            Path::new(&import.args[1]).file_name(),
            Path::new(recorded["env"][2][1].as_str().unwrap()).file_name()
        );
        for name in [&recorded["env"][0][0], &recorded["env"][1][0]] {
            assert!(import.env_value(name.as_str().unwrap()).is_some(), "{name}");
        }
    }

    /// With the files group on and an intact gate, the gateway is launched through the gate from
    /// its staged path and the profile enables the file toolset; the install stays the same. A
    /// missing gate means the plain gateway without it.
    #[test]
    fn launch_runs_the_gateway_through_an_intact_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Hermes, &[ToolGroup::Files])
            .unwrap();
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let a = hosted(tmp.path(), settings, &[]).with_gate(gate);
        let installed = seeded(&a, "", "");
        let log = LogSink::discard();
        let staged = policy::stage(&a.layout, RuntimeKind::Hermes).unwrap();
        let bin = at(&FX.launch.bin, &installed);
        let (variable, credential) = staged.env();

        let specs = a.launch_from(&installed, &log).unwrap();
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.python));
        assert_eq!(specs.gateway.args[0], staged.source().display().to_string());
        assert_eq!(specs.gateway.args[1..], LAUNCH.gateway[..]);
        assert_eq!(
            specs.gateway.env_value(&variable).map(PathBuf::from),
            Some(PathBuf::from(&credential))
        );
        let config: Value =
            serde_json::from_slice(&std::fs::read(staged.credential()).unwrap()).unwrap();
        assert_eq!(
            config["program"],
            bin.join(&LAUNCH.executable).display().to_string()
        );
        assert_eq!(
            config["workspace"],
            tmp.path().join(&FX.workspace_dir).display().to_string()
        );
        let profile: Value =
            serde_saphyr::from_str(&std::fs::read_to_string(a.config_path()).unwrap()).unwrap();
        let toolsets = policy::hermes_toolsets(&[ToolGroup::Files]);
        assert!(toolsets.iter().all(|t| {
            profile["platform_toolsets"]["acp"]
                .as_array()
                .unwrap()
                .contains(&json!(t))
        }));

        install::remove_path(staged.dir()).unwrap();
        let specs = a.launch_from(&installed, &log).unwrap();
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.executable));
        assert_eq!(specs.gateway.env_value(&variable), None);
        let profile: Value =
            serde_saphyr::from_str(&std::fs::read_to_string(a.config_path()).unwrap()).unwrap();
        assert_eq!(profile["platform_toolsets"]["acp"], json!([]));
    }

    /// Turning native tools off over a profile a launch with them on wrote (README "To turn
    /// commands off"): with `native_tools.hermes` empty and the gate still intact, the next
    /// launch runs the plain gateway with no gate in its environment and rewrites the profile to
    /// the one without native tools, EVY's tool server included. Turning them on again runs the
    /// gateway through the gate again.
    #[test]
    fn a_launch_with_native_tools_off_drops_the_gate_from_an_existing_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let tools = ToolEndpoint::fixture();
        let adapter = |groups: &[ToolGroup]| {
            let settings = crate::config::Settings::defaults()
                .with_native_tools(RuntimeKind::Hermes, groups)
                .unwrap();
            hosted(tmp.path(), settings, &[])
                .with_gate(gate.clone())
                .with_tools(tools.clone())
        };
        let on = [ToolGroup::Files, ToolGroup::Shell];
        let off = adapter(&[]);
        let installed = seeded(&off, "", "");
        let bin = at(&FX.launch.bin, &installed);
        let staged = policy::stage(&off.layout, RuntimeKind::Hermes).unwrap();
        let (variable, _) = staged.env();
        let log = LogSink::discard();
        let profile = || -> Value {
            serde_saphyr::from_str(&std::fs::read_to_string(off.config_path()).unwrap()).unwrap()
        };
        let native = |profile: &Value| {
            let acp = profile["platform_toolsets"]["acp"]
                .as_array()
                .unwrap()
                .clone();
            (policy::hermes_toolsets(&on).iter()).any(|t| acp.contains(&json!(t)))
        };

        let specs = adapter(&on).launch_from(&installed, &log).unwrap();
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.python));
        assert!(specs.gateway.env_value(&variable).is_some());
        assert!(native(&profile()));

        let specs = off.launch_from(&installed, &log).unwrap();
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.executable));
        assert_eq!(specs.gateway.args, LAUNCH.gateway);
        assert_eq!(specs.gateway.env_value(&variable), None);
        assert_eq!(
            std::fs::read_to_string(off.config_path()).unwrap(),
            profiles::render_hermes(&off.model, Some(&tools), None).unwrap()
        );
        assert!(!native(&profile()));
        assert!(profile()["mcp_servers"][tools.server_name()].is_object());

        let specs = adapter(&on).launch_from(&installed, &log).unwrap();
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.python));
        assert!(native(&profile()));
    }
}
