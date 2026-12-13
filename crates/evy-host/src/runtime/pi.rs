//! Pi adapter: `@earendil-works/pi-coding-agent` + `pi-acp` in Docker, one container per ACP
//! connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build the [`image::pi`] tag from its Dockerfile template and inputs if missing; render `models.json`, `settings.json`, `mcp.json`, `SYSTEM.md` into `<pi-home>/agent/` from `config/runtimes/pi/` and the settings (EVY-managed, overwritten each start); create the workspace |
//! | `start` | `docker rm -f <name>`; spawn `docker run -i --rm --name <name> <image>` with the Pi home and workspace bind-mounted, as the ACP child |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `runtime::write_atomic`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the session's file |
//! | `stop` | wait, within the stop timeout, for `--rm` to remove the container after the client exited, then `docker rm -f` |
//!
//! Native tools (`native_tools.pi` in the settings, packaged empty) run only behind EVY's gate,
//! `runtimes/pi/evy-approval.ts` (see [`policy`]): `prepare` stages it, every `start` verifies it,
//! writes this launch's gate file, mounts its directory read-only and names the extension in
//! `settings.json`. A missing or modified gate leaves the extension out: Pi then runs with EVY's
//! tools only.
//!
//! Facts: `NPM_CONFIG_OFFLINE=true` is baked into the image; `defaultTools: []` excludes native
//! tools and the managed `mcp.json` supplies EVY's tools. `samplingParams.reasoning_effort: "none"`
//! turns thinking off; the provider needs a placeholder `apiKey`. Capabilities: `loadSession`,
//! `sessionCapabilities: {list, close, delete}`, no `session/resume`. `session/load` finds any
//! `*.jsonl` under `agent/sessions/` by the id in its header and replays history as message chunks.
//! Stop: `session/cancel` and wait for `stopReason: "cancelled"` before closing stdin (closing
//! stdin mid-turn leaves an unanswered user message in Pi's file).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use serde_json::Value;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{
    AcpSettings, DataLayout, DockerSettings, HostConfig, ModelSettings, PiLifecycle, ToolSettings,
};
use crate::contracts::PI_SESSION;
use crate::record::now_ms;
use crate::runtime::docker::{Docker, Mount, RunSpec};
use crate::runtime::policy::{Activation, GateConfig, GateEndpoint, ToolGroup};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name, image, pi_session, policy, profiles, valid_session_id, write_atomic,
    write_atomic_private,
};
use crate::tools::ToolEndpoint;

pub struct PiAdapter {
    layout: DataLayout,
    model: ModelSettings,
    docker: DockerSettings,
    lifecycle: PiLifecycle,
    acp: AcpSettings,
    container: String,
    tools: Option<ToolEndpoint>,
    /// The native tool groups the settings enable.
    groups: Vec<ToolGroup>,
    /// The permission route the gate asks; without one no native tool is activated.
    gate: Option<GateEndpoint>,
    timing: ToolSettings,
    /// The sink handed to the last `start`, for `discard_session` and `stop` log lines.
    log: Mutex<LogSink>,
}

impl PiAdapter {
    /// `host_id` names the container (`evy-<first 8 chars>-pi`). Never fails: Docker is located
    /// lazily, so a missing Docker shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig, host_id: &str) -> Self {
        PiAdapter {
            layout: config.layout(),
            model: config.settings.model().clone(),
            docker: config.settings.docker().clone(),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.pi().clone(),
            container: container_name(host_id, RuntimeKind::Pi),
            tools: None,
            groups: config.settings.native_tools(RuntimeKind::Pi).to_vec(),
            gate: None,
            timing: config.settings.tools(),
            log: Mutex::new(LogSink::discard()),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    /// The permission route the gate asks (the engine passes Pi's adapter credential).
    pub fn with_gate(mut self, gate: GateEndpoint) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Writes the profile and returns the `docker run` arguments of the next start. With a native
    /// tool group on, verifies the staged gate first: only an intact gate is mounted and named
    /// in the profile; otherwise Pi starts with EVY's tools alone and `log` says why.
    pub fn launch(&self, log: &LogSink) -> Result<RunSpec> {
        let workspace = &image::pi().container.workspace;
        let activation = policy::activate(
            &self.layout,
            RuntimeKind::Pi,
            &self.groups,
            self.gate.as_ref(),
            |gate| {
                GateConfig::new(
                    RuntimeKind::Pi,
                    gate,
                    &self.groups,
                    self.timing,
                    workspace,
                    None,
                )
            },
        )
        .unwrap_or_else(|e| {
            log.warn(
                RuntimeKind::Pi.as_str(),
                format!("native tools stay off: {e:#}"),
            );
            None
        });
        self.write_config(activation.as_ref())?;
        let mut spec = self.run_spec();
        if let Some(activation) = &activation {
            spec.mounts.push(activation.mount());
            spec.env.push(activation.env());
        }
        Ok(spec)
    }

    /// `<pi-home>/agent` (Pi's `PI_CODING_AGENT_DIR`).
    pub fn agent_dir(&self) -> PathBuf {
        self.layout.pi_home().join(&PI_SESSION.layout.agent_dir)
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
            .join(&image::pi().container.import_dir)
            .join(format!("{session_id}.{}", PI_SESSION.layout.extension))
    }

    /// The `docker run` arguments of the ACP child.
    pub fn run_spec(&self) -> RunSpec {
        let image = image::pi();
        RunSpec {
            name: self.container.clone(),
            image: image.tag.clone(),
            mounts: vec![
                Mount::new(self.layout.pi_home(), &image.container.home),
                Mount::new(self.layout.pi_workspace(), &image.container.workspace),
            ],
            ..RunSpec::default()
        }
    }

    fn log(&self) -> LogSink {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Write the EVY-managed config files and create the mount directories.
    fn write_config(&self, gate: Option<&Activation>) -> Result<()> {
        let agent = self.agent_dir();
        for dir in [
            agent
                .join(&PI_SESSION.layout.sessions_dir)
                .join(&image::pi().container.import_dir),
            self.layout.pi_workspace(),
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

    /// Polls until the container is gone or `limit` elapsed; true if it is gone. Each `docker ps`
    /// is bounded by the time left, so a stalled daemon cannot hold `stop` past `limit`.
    async fn wait_gone(&self, docker: &Docker, limit: Duration) -> Result<bool> {
        let deadline = Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match docker.ps_names_within(&self.container, remaining).await {
                Ok(names) if !names.contains(&self.container) => return Ok(true),
                Ok(_) => {}
                // Out of time while `docker ps` ran: not known to be gone. Intended: `stop` then
                // `rm -f`s it, which is safe for Pi's one-per-connection container and succeeds
                // when it is already missing.
                Err(_) if Instant::now() >= deadline => return Ok(false),
                Err(e) => return Err(e),
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(self.lifecycle.stop_poll).await;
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
        let image = image::pi();
        RuntimeDescription {
            kind: RuntimeKind::Pi,
            image: image.tag.clone(),
            container: self.container.clone(),
            session_cwd: image.container.workspace.clone(),
            versions: image.versions.clone(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        let docker = Docker::locate(&self.docker)?;
        let image = image::pi();
        progress.report("checking the Pi image…");
        image
            .build_if_missing(&docker, progress, "building the Pi image…")
            .await?;
        progress.report("writing Pi settings…");
        if !self.groups.is_empty() && self.gate.is_some() {
            // A failure here shows at `start`, which then runs without native tools and logs why.
            let _ = policy::stage(&self.layout, RuntimeKind::Pi);
        }
        self.write_config(None)
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        *self.log.lock().unwrap_or_else(|e| e.into_inner()) = log.clone();
        let docker = Docker::locate(&self.docker)?;
        docker.rm_force(&self.container).await?;
        // `prepare` wrote them already; rewriting keeps a manual edit from surviving a restart.
        let spec = self.launch(&log)?;
        let cmd = docker.run_interactive_command(&spec);
        log.info(
            RuntimeKind::Pi.as_str(),
            format!("starting container {}", self.container),
        );
        match crate::acp::AcpConnection::spawn(cmd, log.clone(), &self.acp).await {
            Ok((conn, info)) => Ok(StartedRuntime { conn, info }),
            Err(e) => {
                if let Err(rm) = docker.rm_force(&self.container).await {
                    log.warn(
                        RuntimeKind::Pi.as_str(),
                        format!("removing {} failed: {rm:#}", self.container),
                    );
                }
                Err(e.context(format!("starting Pi in {}", self.container)))
            }
        }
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
        let contents = pi_session::render(
            session_id,
            &image::pi().container.workspace,
            model,
            turns,
            now_ms(),
        );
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
        let docker = Docker::locate(&self.docker)?;
        // The client has exited (or was killed); `--rm` normally removes the container shortly.
        if self.wait_gone(&docker, self.lifecycle.stop_wait).await? {
            return Ok(());
        }
        self.log().warn(
            RuntimeKind::Pi.as_str(),
            format!(
                "{} still exists after the client exited; removing it",
                self.container
            ),
        );
        if let Err(e) = docker.rm_force(&self.container).await {
            // Racing with `--rm` ("removal already in progress") is fine once it is gone.
            if !self.wait_gone(&docker, self.lifecycle.stop_wait).await? {
                return Err(e.context(format!("removing {}", self.container)));
            }
        }
        Ok(())
    }

    async fn cleanup(&self) -> Result<()> {
        Docker::locate(&self.docker)?
            .rm_force(&self.container)
            .await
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
        container: String,
        mounts: Mounts,
        import_path: ImportPath,
        layout: Layout,
        /// Octal permission bits of the owner-only MCP config.
        private_mode: String,
        stale_files: StaleFiles,
        model_override: ModelOverride,
        import: Import,
        native: Native,
        wait_gone: WaitGone,
        session_ids: SessionIds,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostFixture {
        name: String,
        data_dir: String,
        id: String,
        short_id: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Mounts {
        home: String,
        workspace: String,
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

    /// Fake `docker` scripts and the limits `wait_gone` is given; `{container}` is the adapter's.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WaitGone {
        stalled_script: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        stalled_limit_ms: Duration,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        stalled_bound_ms: Duration,
        down_script: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        down_limit_ms: Duration,
        listed_script: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        listed_limit_ms: Duration,
        empty_script: String,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        empty_limit_ms: Duration,
        /// Lists the container while `{marker}` exists in the fake's scratch dir.
        until_gone_script: String,
        marker: String,
        /// When the test removes the marker, after `wait_gone` started.
        #[serde(deserialize_with = "crate::config::operational::millis")]
        gone_after_ms: Duration,
        /// Poll cadences compared, smallest first.
        #[serde(deserialize_with = "crate::config::operational::millis_list")]
        polls_ms: Vec<Duration>,
        #[serde(deserialize_with = "crate::config::operational::millis")]
        until_gone_limit_ms: Duration,
        /// Checks allowed beyond one per poll while the container was listed.
        extra_checks: usize,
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
        PiAdapter::new(&HostConfig::new(&h.name, &h.data_dir), &h.id)
    }

    /// An adapter writing below `root`.
    fn adapter_in(root: &Path) -> PiAdapter {
        PiAdapter::new(&HostConfig::new(&FX.host.name, root), &FX.host.short_id)
    }

    #[test]
    fn names_and_description() {
        let want = &image::expected_images()["pi"];
        let a = adapter();
        let d = a.describe();
        assert_eq!(d.kind, RuntimeKind::Pi);
        assert_eq!(d.image, image::pi().tag);
        assert_eq!(d.container, FX.container);
        assert_eq!(d.session_cwd, want["workspace"]);
        assert_eq!(serde_json::to_value(&d.versions).unwrap(), want["versions"]);
        assert_eq!(a.kind(), RuntimeKind::Pi);
    }

    #[test]
    fn run_spec_mounts_home_and_workspace() {
        let want = &image::expected_images()["pi"];
        let spec = adapter().run_spec();
        assert_eq!(spec.name, FX.container);
        assert_eq!(spec.image, image::pi().tag);
        assert_eq!(
            spec.mounts,
            vec![
                Mount::new(&FX.mounts.home, want["home"].as_str().unwrap()),
                Mount::new(&FX.mounts.workspace, want["workspace"].as_str().unwrap()),
            ]
        );
        assert!(spec.entrypoint.is_none() && spec.args.is_empty() && spec.user.is_none());
        assert_eq!(
            adapter().import_path(&FX.import_path.session_id),
            Path::new(&FX.import_path.path)
        );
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
        let a = PiAdapter::new(
            &HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings),
            &FX.host.short_id,
        );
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
        assert!(text.contains(&i.cwd_field));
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

    /// `stop`'s wait is bounded even when `docker ps` never answers; a failing `docker ps` is
    /// still an error.
    #[tokio::test]
    async fn waiting_for_the_container_is_bounded_by_its_deadline() {
        use crate::runtime::docker::tests::fake_docker;
        let w = &FX.wait_gone;
        let a = adapter();
        let (_dir, stalled) = fake_docker(&w.stalled_script);
        let started = Instant::now();
        let gone = a.wait_gone(&stalled, w.stalled_limit_ms).await.unwrap();
        assert!(!gone);
        assert!(started.elapsed() < w.stalled_bound_ms);

        let (_dir, down) = fake_docker(&w.down_script);
        let err = a.wait_gone(&down, w.down_limit_ms).await.unwrap_err();
        assert!(err.to_string().contains("Cannot connect"), "{err:#}");

        let listed_script = fill(&w.listed_script, &[("container", &FX.container)]);
        let (_dir, listed) = fake_docker(&listed_script);
        assert!(!a.wait_gone(&listed, w.listed_limit_ms).await.unwrap());
        let (_dir, empty) = fake_docker(&w.empty_script);
        assert!(a.wait_gone(&empty, w.empty_limit_ms).await.unwrap());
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

    /// `stop` checks Docker once per configured poll while the container is still listed: a
    /// larger poll means fewer `docker ps` calls for the same wait.
    #[tokio::test]
    async fn waiting_for_the_container_checks_docker_once_per_poll() {
        use crate::runtime::docker::tests::{calls, fake_docker};
        let w = &FX.wait_gone;
        let h = &FX.host;
        let script = fill(
            &w.until_gone_script,
            &[("marker", &w.marker), ("container", &FX.container)],
        );
        let mut counts = Vec::new();
        for &poll in &w.polls_ms {
            let settings =
                crate::config::Settings::defaults_with(|o| o.timing.poll = poll).unwrap();
            let a = PiAdapter::new(
                &HostConfig::new(&h.name, &h.data_dir).with_settings(settings),
                &h.id,
            );
            assert_eq!(a.lifecycle.stop_poll, poll);
            let (dir, docker) = fake_docker(&script);
            let marker = dir.path().join(&w.marker);
            std::fs::write(&marker, "").unwrap();
            let started = Instant::now();
            let (gone, ()) = tokio::join!(a.wait_gone(&docker, w.until_gone_limit_ms), async {
                tokio::time::sleep(w.gone_after_ms).await;
                std::fs::remove_file(&marker).unwrap();
            });
            assert!(gone.unwrap(), "poll {poll:?}");
            assert!(started.elapsed() >= w.gone_after_ms);
            let checks = calls(&dir).len();
            // Polls are at least `poll` apart, so the listed period allows at most one check per
            // poll (plus the first and the one that finds it gone). At least one check saw it
            // listed and one saw it gone.
            let most = usize::try_from(w.gone_after_ms.as_millis() / poll.as_millis()).unwrap()
                + w.extra_checks;
            assert!(
                checks > 1 && checks <= most,
                "poll {poll:?}: {checks} checks, at most {most}"
            );
            counts.push(checks);
        }
        assert!(
            counts.windows(2).all(|pair| pair[0] > pair[1]),
            "a larger poll checks less often: {counts:?}"
        );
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

    /// With the files group on and an intact gate, a launch mounts only the gate's directory,
    /// read-only, tells Pi where its file is and loads the extension; the image stays the same.
    /// A modified gate leaves all of that out.
    #[test]
    fn launch_activates_only_an_intact_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Pi, &[ToolGroup::Files])
            .unwrap();
        let config = HostConfig::new(&FX.host.name, tmp.path()).with_settings(settings);
        let gate = GateEndpoint::from(crate::tools::permissions::PermissionEndpoint::fixture());
        let a = PiAdapter::new(&config, &FX.host.id).with_gate(gate);
        let log = LogSink::discard();
        let staged = policy::stage(&a.layout, RuntimeKind::Pi).unwrap();

        let spec = a.launch(&log).unwrap();
        assert_eq!(spec.image, a.run_spec().image);
        let mounts: Vec<_> = spec.mounts.iter().filter(|m| m.read_only).collect();
        assert_eq!(mounts, [&staged.mount()]);
        assert!(spec.env.contains(&staged.env()));
        let settings_file = a.agent_dir().join(&PI_SESSION.layout.settings);
        let extension = policy::container_source(RuntimeKind::Pi);
        assert!(
            std::fs::read_to_string(&settings_file)
                .unwrap()
                .contains(&extension)
        );

        let source = staged.dir().join(
            policy::container_source(RuntimeKind::Pi)
                .rsplit('/')
                .next()
                .unwrap(),
        );
        std::fs::write(&source, "export default function () {}\n").unwrap();
        let spec = a.launch(&log).unwrap();
        assert_eq!(spec, a.run_spec());
        assert!(
            !std::fs::read_to_string(&settings_file)
                .unwrap()
                .contains(&extension)
        );
    }
}
