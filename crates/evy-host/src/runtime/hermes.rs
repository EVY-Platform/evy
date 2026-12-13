//! Hermes adapter: slim Hermes image, long-lived gateway container plus a disposable
//! `hermes -p evy acp` process per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build the [`image::hermes`] tag from its Dockerfile template and inputs if missing; render `<hermes-data>/profiles/evy/config.yaml` from `config/runtimes/hermes/config.yaml` and the settings; create the workspace |
//! | `start` | `docker stop -t <stop timeout> <name>`, then `docker rm -f` (a gateway left by a dead ACP process may still own a turn); `docker run -d --name <name>` with the profile data and workspace bind-mounted (if that fails, `stop` again); then retry, within the start timeout, spawning `docker exec -i -w <workspace> <name> hermes -p evy acp` until `initialize` **and** `session/list` succeed (`hermes gateway status` can exit 0 while the gateway is down) |
//! | `import_history` | write JSON to `<hermes-data>/<import dir>/<session_id>.json`; `docker exec -i -e HERMES_HOME=<profile> -e PYTHONPATH=<hermes> <name> <python> - <import file>` with [`IMPORT_SCRIPT`] on stdin; delete the JSON. No rename call: titles stay in EVY |
//! | `discard_session` | nothing (old sessions stay in the profile) |
//! | `stop` | `docker stop -t <stop timeout> <name>`, then `docker rm -f` |
//!
//! Native tools (`native_tools.hermes` in the settings, packaged empty) run only behind EVY's
//! gate, `runtimes/hermes/evy_policy.py` (see [`policy`]): `prepare` stages it; every `start`
//! verifies it, writes this launch's gate file, adds the group's toolsets to the profile, mounts
//! the gate's directory read-only and launches the gateway *through* the gate, which wraps
//! Hermes' tool dispatch before the gateway starts. A missing or modified gate means the plain
//! gateway without those toolsets: chat and EVY's tools keep working.
//!
//! Settling after Stop or an expired question: the engine cancels the turn and waits for it to
//! end ([`HermesAdapter::settle`]). Only if the gateway is still busy past the grace does it stop
//! and remove the gateway container; supervision then starts it again.
//!
//! Paths and versions come from `config/runtimes/hermes/image.json`, timings from
//! `config/timing.json`.
//!
//! Facts: the gateway (not `hermes acp`) owns `state.db` and runs turns, so closing the ACP
//! process's stdin does **not** cancel a turn. Re-importing an existing session id fails with
//! `revision_conflict` (the engine always passes a fresh id). Never write `state.db` directly.
//! Never hard-kill mid-turn (the session blocks for minutes behind a stale lock): `session/cancel`
//! and wait, close stdin, then `docker stop`. Do not use `docker run -i <image> acp` (startup text
//! pollutes stdout). Capabilities: `loadSession`, `sessionCapabilities: {fork, list, resume}`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{
    AcpSettings, DataLayout, DockerSettings, HermesLifecycle, HostConfig, ModelSettings,
    ToolSettings,
};
use crate::contracts::{HERMES_SESSION, SESSIONS, fill};
use crate::runtime::docker::{Docker, ExecSpec, Mount, RunSpec};
use crate::runtime::policy::{Activation, GateConfig, GateEndpoint, ToolGroup};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name, image, policy, profiles, valid_session_id, write_atomic, write_atomic_private,
};
use crate::tools::ToolEndpoint;

pub const IMPORT_SCRIPT: &str = include_str!("../../../../runtimes/hermes/import_session.py");

pub struct HermesAdapter {
    layout: DataLayout,
    model: ModelSettings,
    docker: DockerSettings,
    lifecycle: HermesLifecycle,
    acp: AcpSettings,
    container: String,
    tools: Option<ToolEndpoint>,
    /// The native tool groups the settings enable.
    groups: Vec<ToolGroup>,
    /// The permission route the gate asks; without one no native tool is activated.
    gate: Option<GateEndpoint>,
    timing: ToolSettings,
}

impl HermesAdapter {
    /// `host_id` names the container (`evy-<first 8 chars>-hermes`). Never fails: Docker is located
    /// lazily, so a missing Docker shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig, host_id: &str) -> Self {
        HermesAdapter {
            layout: config.layout(),
            model: config.settings.model().clone(),
            docker: config.settings.docker().clone(),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.hermes().clone(),
            container: container_name(host_id, RuntimeKind::Hermes),
            tools: None,
            groups: config.settings.native_tools(RuntimeKind::Hermes).to_vec(),
            gate: None,
            timing: config.settings.tools(),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    /// The permission route the gate asks (the engine passes Hermes' adapter credential).
    pub fn with_gate(mut self, gate: GateEndpoint) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Writes the profile and returns the gateway's `docker run -d` arguments. With a native
    /// tool group on, verifies the staged gate first: only an intact gate is mounted, adds its
    /// toolsets and launches the gateway; otherwise the plain gateway runs with EVY's tools alone
    /// and `log` says why.
    pub fn launch(&self, log: &LogSink) -> Result<RunSpec> {
        let image = image::hermes();
        let activation = policy::activate(
            &self.layout,
            RuntimeKind::Hermes,
            &self.groups,
            self.gate.as_ref(),
            |gate| {
                GateConfig::new(
                    RuntimeKind::Hermes,
                    gate,
                    &self.groups,
                    self.timing,
                    &image.container.workspace,
                    image.entrypoint.last().map(String::as_str),
                )
            },
        )
        .unwrap_or_else(|e| {
            log.warn(
                RuntimeKind::Hermes.as_str(),
                format!("native tools stay off: {e:#}"),
            );
            None
        });
        self.write_files(activation.as_ref())?;
        let mut spec = self.run_spec();
        if let Some(activation) = &activation {
            spec.mounts.push(activation.mount());
            spec.env.push(activation.env());
            // `<init> -- <python> <gate> <command>`: the gate wraps the dispatch, then runs
            // Hermes' own entry point. Without the gate there is no gated gateway.
            let (init, rest) = image
                .entrypoint
                .split_first()
                .context("the Hermes image has no entrypoint")?;
            let prefix = &rest[..rest.len().saturating_sub(1)];
            spec.entrypoint = Some(init.clone());
            spec.args = prefix
                .iter()
                .cloned()
                .chain([
                    image.container.python.clone(),
                    policy::container_source(RuntimeKind::Hermes),
                ])
                .chain(image.command.iter().cloned())
                .collect();
        }
        Ok(spec)
    }

    /// After Stop or an expired question: waits up to `grace` for the gateway to finish the
    /// call it is running (`idle` reports whether it has). If it has not, stops and removes the
    /// gateway container, so nothing the owner did not allow can still happen; the caller's
    /// supervision starts it again. Returns whether the gateway had to be stopped.
    pub async fn settle<F, Fut>(&self, grace: Duration, idle: F) -> Result<bool>
    where
        F: FnMut() -> Fut + Send,
        Fut: std::future::Future<Output = bool> + Send,
    {
        self.settle_with(&Docker::locate(&self.docker)?, grace, idle)
            .await
    }

    /// [`HermesAdapter::settle`] with a given `docker`.
    async fn settle_with<F, Fut>(
        &self,
        docker: &Docker,
        grace: Duration,
        mut idle: F,
    ) -> Result<bool>
    where
        F: FnMut() -> Fut + Send,
        Fut: std::future::Future<Output = bool> + Send,
    {
        let deadline = Instant::now() + grace;
        loop {
            if idle().await {
                return Ok(false);
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(self.lifecycle.ready_retry.min(grace)).await;
        }
        self.stop_with(docker).await?;
        Ok(true)
    }

    pub fn container(&self) -> &str {
        &self.container
    }

    /// `<hermes-data>/profiles/evy/config.yaml`.
    pub fn config_path(&self) -> PathBuf {
        profile_dir(&self.layout.hermes_data()).join(&HERMES_SESSION.layout.config)
    }

    /// Write the EVY-managed profile config and create the mount directories. Overwrites the
    /// config every time, so EVY's settings always win.
    fn write_files(&self, gate: Option<&Activation>) -> Result<()> {
        let workspace = self.layout.hermes_workspace();
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("creating {}", workspace.display()))?;
        let config = profiles::render_hermes(&self.model, self.tools.as_ref(), gate)?;
        if self.tools.is_some() {
            // Holds this launch's tool credential: owner-only.
            write_atomic_private(&self.config_path(), config.as_bytes())
        } else {
            write_atomic(&self.config_path(), config.as_bytes())
        }
    }

    /// One readiness attempt: spawn `hermes -p evy acp` and require `session/list` to answer.
    async fn connect(&self, docker: &Docker, log: &LogSink) -> Result<StartedRuntime> {
        let cmd = docker.exec_command(&self.container, &acp_exec_spec());
        let (conn, info) = AcpConnection::spawn(cmd, log.clone(), &self.acp).await?;
        match conn.list_sessions().await {
            Ok(_) => Ok(StartedRuntime { conn, info }),
            Err(e) => {
                conn.shutdown(self.lifecycle.probe_shutdown_grace).await;
                Err(e)
            }
        }
    }

    /// `docker stop -t 10` (graceful), then `docker rm -f`. Both tolerate a missing container.
    async fn stop_container(&self) -> Result<()> {
        self.stop_with(&Docker::locate(&self.docker)?).await
    }

    /// [`HermesAdapter::stop_container`] with a given `docker`.
    async fn stop_with(&self, docker: &Docker) -> Result<()> {
        docker
            .stop(&self.container, self.lifecycle.stop_timeout_secs)
            .await
            .with_context(|| format!("stopping {}", self.container))?;
        docker.rm_force(&self.container).await
    }

    /// `docker run -d` the gateway. A failed (e.g. timed-out) run may still have started it, so
    /// stop it gracefully before returning the run's error; a failed cleanup is only logged.
    async fn run_gateway(&self, docker: &Docker, log: &LogSink, spec: &RunSpec) -> Result<()> {
        let Err(error) = docker.run_detached(spec).await else {
            return Ok(());
        };
        if let Err(e) = self.stop_with(docker).await {
            log.warn(
                RuntimeKind::Hermes.as_str(),
                format!(
                    "could not clean up {} after a failed start: {e:#}",
                    self.container
                ),
            );
        }
        Err(error)
    }
}

#[async_trait]
impl RuntimeAdapter for HermesAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Hermes
    }

    fn describe(&self) -> RuntimeDescription {
        let image = image::hermes();
        RuntimeDescription {
            kind: RuntimeKind::Hermes,
            image: image.tag.clone(),
            container: self.container.clone(),
            session_cwd: image.container.workspace.clone(),
            versions: image.versions.clone(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking Docker…");
        let docker = Docker::locate(&self.docker)?;
        image::hermes()
            .build_if_missing(&docker, progress, "building the Hermes image…")
            .await?;
        progress.report("writing Hermes config…");
        if !self.groups.is_empty() && self.gate.is_some() {
            // A failure here shows at `start`, which then runs without native tools and logs why.
            let _ = policy::stage(&self.layout, RuntimeKind::Hermes);
        }
        self.write_files(None)
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        let docker = Docker::locate(&self.docker)?;
        // A supervised restart can find the gateway still running a turn (only the ACP process
        // died): stop it gracefully so it releases its session locks.
        self.stop_container().await?;
        // `prepare` normally wrote these already; rewriting drops anything the last run saved
        // (such as a command exception) and checks the gate again.
        let spec = self.launch(&log)?;
        let started = Instant::now();
        self.run_gateway(&docker, &log, &spec).await?;
        log.info(
            RuntimeKind::Hermes.as_str(),
            format!("started {} (gateway); waiting for ACP", self.container),
        );

        let ready_timeout = self.lifecycle.ready_timeout;
        let ready_retry = self.lifecycle.ready_retry;
        let deadline = started + ready_timeout;
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt = tokio::time::timeout(remaining, self.connect(&docker, &log)).await;
            let error = match attempt {
                Ok(Ok(started_runtime)) => {
                    log.info(
                        RuntimeKind::Hermes.as_str(),
                        format!(
                            "{} ready in {} ms ({attempts} attempt{})",
                            self.container,
                            started.elapsed().as_millis(),
                            if attempts == 1 { "" } else { "s" }
                        ),
                    );
                    return Ok(started_runtime);
                }
                Ok(Err(e)) => e,
                Err(_) => anyhow!("timed out"),
            };
            if Instant::now() + ready_retry >= deadline {
                // Leave nothing half-started behind.
                let _ = self.stop_container().await;
                bail!(
                    "Hermes did not become ready within {}s ({attempts} attempts): {error:#}",
                    ready_timeout.as_secs()
                );
            }
            log.debug(
                RuntimeKind::Hermes.as_str(),
                format!("ACP not ready yet (attempt {attempts}): {error:#}"),
            );
            tokio::time::sleep(ready_retry).await;
        }
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        self.import_with(&Docker::locate(&self.docker)?, session_id, turns)
            .await
    }

    async fn discard_session(&self, _conn: &AcpConnection, _session_id: &str) {
        // Old imports stay in the profile; Hermes has no cheap per-session delete over ACP.
    }

    async fn stop(&self) -> Result<()> {
        self.stop_container().await
    }

    async fn cleanup(&self) -> Result<()> {
        self.stop_container().await
    }
}

impl HermesAdapter {
    /// `import_history` with a given `docker`. The staging file (a full copy of the chat) is
    /// removed when this returns or is dropped, e.g. when quitting aborts a slow import.
    async fn import_with(
        &self,
        docker: &Docker,
        session_id: &str,
        turns: &[HistoryTurn],
    ) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported Hermes session id {session_id:?}"
        );
        let file = self.import_file(session_id);
        let spec = import_spec(session_id, turns);
        let bytes = serde_json::to_vec(&spec).context("encoding the Hermes import")?;
        write_atomic(&file, &bytes)?;
        let _staged = RemoveOnDrop(file);

        docker
            .exec_capture(
                &self.container,
                &import_exec_spec(session_id, self.lifecycle.import_timeout),
                Some(IMPORT_SCRIPT.as_bytes()),
            )
            .await?
            .check(&format!("Hermes import of session {session_id}"))
            .map(|_| ())
    }

    /// `<hermes-data>/evy-import/<session_id>.json`.
    fn import_file(&self, session_id: &str) -> PathBuf {
        self.layout
            .hermes_data()
            .join(&image::hermes().container.import_dir)
            .join(import_file_name(session_id))
    }

    /// The gateway's `docker run` arguments without a gate.
    pub fn run_spec(&self) -> RunSpec {
        let image = image::hermes();
        RunSpec {
            name: self.container.clone(),
            image: image.tag.clone(),
            mounts: vec![
                Mount::new(self.layout.hermes_data(), &image.container.data),
                Mount::new(self.layout.hermes_workspace(), &image.container.workspace),
            ],
            // The image's entrypoint runs the gateway; the slim image already runs as `hermes`.
            ..RunSpec::default()
        }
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
        .join(&image::hermes().container.profile)
}

/// `docker exec -i -w /workspace <name> hermes -p evy acp`.
fn acp_exec_spec() -> ExecSpec {
    ExecSpec {
        interactive: true,
        workdir: Some(image::hermes().container.workspace.clone()),
        args: HERMES_SESSION
            .acp_command
            .iter()
            .map(|arg| fill(arg, &[("profile", &image::hermes().container.profile)]))
            .collect(),
        ..ExecSpec::default()
    }
}

/// `<session_id>.json`: the import file of a session.
fn import_file_name(session_id: &str) -> String {
    format!("{session_id}.{}", HERMES_SESSION.layout.import_extension)
}

/// The import script run with `python - <import file>` (script on stdin) against the profile.
fn import_exec_spec(session_id: &str, timeout: Duration) -> ExecSpec {
    let container = &image::hermes().container;
    let data = &container.data;
    let profiles = &HERMES_SESSION.layout.profiles_dir;
    let profile = &container.profile;
    let import_dir = &container.import_dir;
    ExecSpec {
        interactive: true,
        env: vec![
            (
                HERMES_SESSION.environment.home.clone(),
                format!("{data}/{profiles}/{profile}"),
            ),
            (
                HERMES_SESSION.environment.python_path.clone(),
                container.python_path.clone(),
            ),
        ],
        timeout: Some(timeout),
        args: vec![
            container.python.clone(),
            HERMES_SESSION.stdin_script.clone(),
            format!("{data}/{import_dir}/{}", import_file_name(session_id)),
        ],
        ..ExecSpec::default()
    }
}

/// The import script's input: one user and one assistant message per turn, in order, and the
/// gateway call that imports them (`import` in `config/contracts/hermes-session.json`).
pub fn import_spec(session_id: &str, turns: &[HistoryTurn]) -> Value {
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
        "cwd": image::hermes().container.workspace,
        "source": HERMES_SESSION.source,
        "turns": messages,
        "import": HERMES_SESSION.import,
    })
}

/// A Hermes-shaped message uid derived from the canonical turn id and the role, so the same turn
/// always imports with the same uids (`message_uid` in `config/contracts/hermes-session.json`).
pub fn message_uid(turn_id: &str, role: &str) -> String {
    HERMES_SESSION
        .message_uid
        .derive(&[("turn_id", turn_id), ("role", role)])
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::timing::TIMING;

    /// `config/fixtures/host/hermes.json`. `{container}`, `{staging}` and `{seen}` in scripts and
    /// expected calls are filled in by the tests.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        host: HostFixture,
        container: String,
        config_path: String,
        config_file: String,
        workspace_dir: String,
        stale_config: String,
        /// Octal permission bits of the owner-only config.
        private_mode: String,
        mounts: Vec<MountFixture>,
        import_spec: ImportSpecFixture,
        message_uids: MessageUids,
        exec: Exec,
        staging: Staging,
        gateway: Gateway,
        readiness: Readiness,
        session_ids: SessionIds,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostFixture {
        name: String,
        data_dir: String,
        id: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MountFixture {
        host: String,
        container: String,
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

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Exec {
        acp_workdir: String,
        acp_args: Vec<String>,
        import_session_id: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        import_timeout_ms: Duration,
        import_env: Vec<(String, String)>,
        import_args: Vec<String>,
    }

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
    struct Gateway {
        run_fails: String,
        run_and_stop_fail: String,
        run_error: String,
        stop_error: String,
        run_call: String,
        cleanup_calls: Vec<String>,
    }

    /// A fake `docker` whose `exec` (one readiness probe) never answers ACP. Each probe touches
    /// `<pid>.{start}` and `<pid>.{end}` in the fake's scratch dir, and `{overlapped}` if another
    /// probe was still running.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Readiness {
        docker_variable: String,
        script: String,
        overlapped: String,
        start: String,
        end: String,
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
        /// File timestamps may be this much coarser than the clock.
        #[serde(
            rename = "timestamp_slack_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        timestamp_slack: Duration,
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
        serde_json::from_str(include_str!("../../../../config/fixtures/host/hermes.json")).unwrap()
    });

    fn adapter(root: &Path) -> HermesAdapter {
        HermesAdapter::new(&HostConfig::new(&FX.host.name, root), &FX.host.id)
    }

    fn fixture_root() -> &'static Path {
        Path::new(&FX.host.data_dir)
    }

    fn with_container(template: &str) -> String {
        fill(template, &[("container", &FX.container)])
    }

    #[test]
    fn names_and_description() {
        let a = adapter(fixture_root());
        assert_eq!(a.container(), FX.container);
        let want = &image::expected_images()["hermes"];
        let d = a.describe();
        assert_eq!(d.kind, RuntimeKind::Hermes);
        assert_eq!(d.image, image::hermes().tag);
        assert_eq!(d.container, FX.container);
        assert_eq!(d.session_cwd, want["workspace"]);
        assert_eq!(serde_json::to_value(&d.versions).unwrap(), want["versions"]);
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
    fn write_files_creates_mounts_and_overwrites_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let expected = profiles::render_hermes(&a.model, None, None).unwrap();
        a.write_files(None).unwrap();
        assert!(tmp.path().join(&FX.workspace_dir).is_dir());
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
        let spec = import_spec(&f.session_id, &f.turns);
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
            import_spec(&f.empty_session_id, &[])["turns"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn message_uids_are_deterministic_unique_and_hermes_shaped() {
        let f = &FX.message_uids;
        let turns = &f.turns;
        let first = import_spec(&f.session_ids[0], turns);
        let second = import_spec(&f.session_ids[1], turns);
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

    #[test]
    fn exec_specs() {
        let f = &FX.exec;
        let acp = acp_exec_spec();
        assert!(acp.interactive);
        assert_eq!(acp.workdir.as_deref(), Some(f.acp_workdir.as_str()));
        assert_eq!(acp.args, f.acp_args);
        assert_eq!(acp.user, None);

        let import = import_exec_spec(&f.import_session_id, f.import_timeout_ms);
        assert_eq!(import.env, f.import_env);
        assert_eq!(import.args, f.import_args);
        assert_eq!(import.timeout, Some(f.import_timeout_ms));
    }

    #[test]
    fn run_spec_mounts_data_and_workspace() {
        let a = adapter(fixture_root());
        let spec = a.run_spec();
        assert_eq!(spec.name, FX.container);
        assert_eq!(spec.image, image::hermes().tag);
        let mounts: Vec<Mount> = FX
            .mounts
            .iter()
            .map(|m| Mount::new(&m.host, &m.container))
            .collect();
        assert_eq!(spec.mounts, mounts);
        assert_eq!(spec.entrypoint, None);
        assert_eq!(spec.user, None);
        assert!(spec.args.is_empty());
    }

    /// The staging file is removed after the import, and also when the import is dropped
    /// mid-way (quitting aborts it).
    #[tokio::test]
    async fn the_staging_file_never_outlives_the_import() {
        use crate::runtime::docker::tests::fake_docker;
        let f = &FX.staging;
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let turns = [f.turn.clone()];
        let staging = |id: &str| a.import_file(id);

        // The fake `docker exec` saves the staging file it was handed, then succeeds.
        let seen = tmp.path().join(&f.seen_file);
        let staged = staging(&f.ok_session_id).display().to_string();
        let seen_path = seen.display().to_string();
        let (_dir, ok) = fake_docker(&fill(
            &f.ok_script,
            &[("staging", &staged), ("seen", &seen_path)],
        ));
        a.import_with(&ok, &f.ok_session_id, &turns).await.unwrap();
        assert!(
            std::fs::read_to_string(&seen)
                .unwrap()
                .contains(&f.recalled)
        );
        assert!(!staging(&f.ok_session_id).exists());

        let (_dir, fails) = fake_docker(&f.fail_script);
        let err = a
            .import_with(&fails, &f.fail_session_id, &turns)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&f.fail_stderr), "{err:#}");
        assert!(!staging(&f.fail_session_id).exists());

        let (_dir, stalled) = fake_docker(&f.slow_script);
        let mut import = Box::pin(a.import_with(&stalled, &f.slow_session_id, &turns));
        let path = staging(&f.slow_session_id);
        tokio::select! {
            _ = &mut import => panic!("the stalled import finished"),
            _ = async {
                while !path.exists() {
                    tokio::time::sleep(TIMING.poll()).await;
                }
            } => {}
        }
        tokio::time::sleep(TIMING.settle()).await;
        assert!(path.exists(), "staged while the import runs");
        drop(import);
        assert!(!path.exists());
    }

    /// A failed `docker run -d` (a timed-out client may have left the gateway running) stops the
    /// container gracefully and keeps the run's error, even when that cleanup fails too.
    #[tokio::test]
    async fn a_failed_gateway_run_stops_the_container_and_keeps_its_error() {
        use crate::runtime::docker::tests::{calls, fake_docker};
        let g = &FX.gateway;
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());

        let (dir, docker) = fake_docker(&g.run_fails);
        let err = a
            .run_gateway(&docker, &LogSink::discard(), &a.run_spec())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&g.run_error), "{err:#}");
        let argv = calls(&dir);
        assert!(
            argv[0].starts_with(&with_container(&g.run_call)),
            "{argv:?}"
        );
        let cleanup: Vec<String> = g.cleanup_calls.iter().map(|c| with_container(c)).collect();
        assert_eq!(argv[1..], cleanup);

        let (dir, docker) = fake_docker(&g.run_and_stop_fail);
        let (log, mut lines) = LogSink::channel();
        let err = a
            .run_gateway(&docker, &log, &a.run_spec())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&g.run_error), "{err:#}");
        assert!(!format!("{err:#}").contains(&g.stop_error), "{err:#}");
        let warning = lines.try_recv().unwrap();
        assert!(warning.message.contains(&g.stop_error), "{warning:?}");
        // Never a hard kill: no `rm -f` while the graceful stop has not succeeded.
        assert_eq!(calls(&dir)[1..], cleanup[..1]);
    }

    /// Readiness probes run one at a time, at least the configured poll apart, all within one
    /// startup deadline; the error counts every probe.
    #[tokio::test]
    async fn readiness_probes_are_sequential_and_a_poll_apart() {
        use crate::runtime::docker::tests::fake_docker;
        let r = &FX.readiness;
        let script = fill(
            &r.script,
            &[
                ("overlapped", &r.overlapped),
                ("start", &r.start),
                ("end", &r.end),
            ],
        );
        let (dir, docker) = fake_docker(&script);
        let env = crate::config::Environment::from_pairs([(
            r.docker_variable.as_str(),
            docker.binary().as_os_str(),
        )]);
        let settings = crate::config::Settings::resolve_with(&env, |o| {
            o.timing.poll = r.poll;
            o.timing.startup_timeout = r.startup_timeout;
        })
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let a = HermesAdapter::new(
            &HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings),
            &FX.host.id,
        );
        assert_eq!(a.lifecycle.ready_retry, r.poll);
        assert_eq!(a.lifecycle.ready_timeout, r.startup_timeout);

        let err = match a.start(LogSink::discard()).await {
            Ok(_) => panic!("a probe that never answers became ready"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains("did not become ready"), "{err}");
        assert!(
            !dir.path().join(&r.overlapped).exists(),
            "probes overlapped"
        );

        // (start, end) of every probe, in start order. Only the last can lack an end: the
        // startup deadline cuts its attempt short.
        let modified = |path: &Path| std::fs::metadata(path).ok()?.modified().ok();
        let mut probes: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| {
                let path = entry.unwrap().path();
                let pid = path.file_stem()?.to_str()?.to_owned();
                (path.extension()?.to_str()? == r.start).then(|| {
                    let end = dir.path().join(format!("{pid}.{}", r.end));
                    (modified(&path).unwrap(), modified(&end))
                })
            })
            .collect();
        probes.sort();
        assert!(probes.len() > 1, "{err}");
        let attempts: usize = err
            .split(" attempts)")
            .next()
            .and_then(|head| head.rsplit('(').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no attempt count: {err}"));
        // A probe cut short before it marked its start is still an attempt.
        assert!(
            attempts == probes.len() || attempts == probes.len() + 1,
            "{} probes: {err}",
            probes.len()
        );
        for pair in probes.windows(2) {
            let ((_, ended), (next, _)) = (pair[0], pair[1]);
            let ended = ended.expect("only the last probe is cut short");
            let gap = next.duration_since(ended).expect("probes overlapped");
            assert!(gap + r.timestamp_slack >= r.poll, "probes {gap:?} apart");
        }
        let span = probes[probes.len() - 1]
            .0
            .duration_since(probes[0].0)
            .unwrap();
        assert!(span < r.startup_timeout, "probes spanned {span:?}");
        let most = usize::try_from(r.startup_timeout.as_millis() / r.poll.as_millis()).unwrap() + 1;
        assert!(probes.len() <= most, "{} probes", probes.len());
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
    /// travels in the import file under `import`; everything else is unchanged.
    #[test]
    fn import_matches_the_recorded_payload() {
        let golden = golden();
        let inputs = &golden["inputs"];
        let turns: Vec<HistoryTurn> = serde_json::from_value(inputs["turns"].clone()).unwrap();
        let mut spec = import_spec(inputs["session_id"].as_str().unwrap(), &turns);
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

    /// The import now names its file as the script's argument instead of an environment
    /// variable; the profile environment, interpreter and file location are unchanged.
    #[test]
    fn exec_specs_match_the_recorded_commands() {
        let golden = golden();
        let acp = acp_exec_spec();
        assert_eq!(json!(acp.args), golden["acp_exec_spec"]["argv"]);
        assert_eq!(
            acp.workdir.as_deref(),
            golden["acp_exec_spec"]["workdir"].as_str()
        );
        let recorded = &golden["import_exec_spec"];
        let session_id = golden["inputs"]["session_id"].as_str().unwrap();
        let import = import_exec_spec(session_id, FX.exec.import_timeout_ms);
        let env: Vec<Value> = import.env.iter().map(|(k, v)| json!([k, v])).collect();
        let recorded_env = recorded["env"].as_array().unwrap();
        assert_eq!(env, recorded_env[..2]);
        let mut argv = recorded["argv"].as_array().unwrap().clone();
        argv.push(recorded_env[2][1].clone());
        assert_eq!(
            serde_json::to_value(&import.args).unwrap(),
            Value::Array(argv)
        );
    }

    /// With the files group on and an intact gate, the gateway is launched through the gate from
    /// its read-only mount and the profile enables the file toolset; the image stays the same. A
    /// missing gate means the plain gateway without it.
    #[test]
    fn launch_runs_the_gateway_through_an_intact_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Hermes, &[ToolGroup::Files])
            .unwrap();
        let config = HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings);
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let a = HermesAdapter::new(&config, &FX.host.id).with_gate(gate);
        let log = LogSink::discard();
        let staged = policy::stage(&a.layout, RuntimeKind::Hermes).unwrap();
        let image = image::hermes();

        let spec = a.launch(&log).unwrap();
        assert_eq!(spec.image, a.run_spec().image);
        assert!(spec.mounts.contains(&staged.mount()));
        assert!(spec.env.contains(&staged.env()));
        assert_eq!(spec.entrypoint.as_ref(), image.entrypoint.first());
        let source = policy::container_source(RuntimeKind::Hermes);
        let gate_at = spec.args.iter().position(|arg| *arg == source).unwrap();
        assert_eq!(spec.args[gate_at - 1], image.container.python);
        assert_eq!(spec.args[gate_at + 1..], image.command[..]);
        let profile: Value =
            serde_saphyr::from_str(&std::fs::read_to_string(a.config_path()).unwrap()).unwrap();
        let toolsets = policy::hermes_toolsets(&[ToolGroup::Files]);
        assert!(toolsets.iter().all(|t| {
            profile["platform_toolsets"]["acp"]
                .as_array()
                .unwrap()
                .contains(&json!(t))
        }));

        std::fs::remove_dir_all(staged.dir()).unwrap();
        let spec = a.launch(&log).unwrap();
        assert_eq!(spec, a.run_spec());
        let profile: Value =
            serde_saphyr::from_str(&std::fs::read_to_string(a.config_path()).unwrap()).unwrap();
        assert_eq!(profile["platform_toolsets"]["acp"], json!([]));
    }

    /// Settling waits for an idle gateway and leaves it alone; one still busy past the grace is
    /// stopped gracefully and removed.
    #[tokio::test]
    async fn settling_stops_only_a_gateway_still_busy_past_the_grace() {
        use crate::runtime::docker::tests::{calls, fake_docker};
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let (dir, docker) = fake_docker("");
        let stopped = a
            .settle_with(&docker, TIMING.poll(), || async { true })
            .await
            .unwrap();
        assert!(!stopped);
        assert!(calls(&dir).is_empty());

        let stopped = a
            .settle_with(&docker, TIMING.poll(), || async { false })
            .await
            .unwrap();
        assert!(stopped);
        let cleanup: Vec<String> = FX
            .gateway
            .cleanup_calls
            .iter()
            .map(|c| with_container(c))
            .collect();
        assert_eq!(calls(&dir), cleanup);
    }
}
