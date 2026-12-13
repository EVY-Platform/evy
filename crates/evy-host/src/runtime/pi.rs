//! Pi adapter: `@earendil-works/pi-coding-agent` + `pi-acp` in Docker, one container per ACP
//! connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build the [`image::pi`] tag from its Dockerfile template and inputs if missing; render `models.json`, `settings.json`, `mcp.json`, `SYSTEM.md` into `<pi-home>/agent/` from `config/runtimes/pi/` and the settings (EVY-managed, overwritten each start); create the workspace |
//! | `start` | `docker rm -f <name>`; spawn `docker run -i --rm --name <name> --mount type=bind,source=<pi-home>,target=/home/node/.pi --mount type=bind,source=<workspace>,target=/workspace <image>` as the ACP child |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `runtime::write_atomic`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the session's file |
//! | `stop` | wait (≤ 5 s) for `--rm` to remove the container after the client exited, then `docker rm -f` |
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

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::Value;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{
    AcpSettings, DataLayout, DockerSettings, HostConfig, ModelSettings, PiLifecycle,
};
use crate::contracts::PI_SESSION;
use crate::record::now_ms;
use crate::runtime::docker::{Docker, Mount, RunSpec};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name, image, pi_session, profiles, write_atomic, write_atomic_private,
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
            log: Mutex::new(LogSink::discard()),
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
    }

    /// `<pi-home>/agent` (Pi's `PI_CODING_AGENT_DIR`).
    pub fn agent_dir(&self) -> PathBuf {
        self.layout.pi_home().join(&PI_SESSION.layout.agent_dir)
    }

    /// Where `import_history` writes `session_id`.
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
    fn write_config(&self) -> Result<()> {
        let agent = self.agent_dir();
        for dir in [
            agent
                .join(&PI_SESSION.layout.sessions_dir)
                .join(&image::pi().container.import_dir),
            self.layout.pi_workspace(),
        ] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let profile = profiles::render_pi(&self.model, self.tools.as_ref())?;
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

/// Session ids become file names: refuse anything that could escape the sessions directory.
fn check_session_id(session_id: &str, max_bytes: usize) -> Result<()> {
    let ok = !session_id.is_empty()
        && session_id.len() <= max_bytes
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !session_id.starts_with('.');
    if !ok {
        bail!("unsupported session id {session_id:?}");
    }
    Ok(())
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
        if !docker.image_exists(&image.tag).await? {
            progress.report("building the Pi image…");
            docker
                .build_from_stdin(&image.tag, &image.dockerfile, &image.build_args, progress)
                .await?;
        }
        progress.report("writing Pi settings…");
        self.write_config()
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        *self.log.lock().unwrap_or_else(|e| e.into_inner()) = log.clone();
        let docker = Docker::locate(&self.docker)?;
        docker.rm_force(&self.container).await?;
        // `prepare` wrote them already; rewriting keeps a manual edit from surviving a restart.
        self.write_config()?;
        let cmd = docker.run_interactive_command(&self.run_spec());
        log.info(
            &self.lifecycle.log_source,
            format!("starting container {}", self.container),
        );
        match crate::acp::AcpConnection::spawn(cmd, log.clone(), &self.acp).await {
            Ok((conn, info)) => Ok(StartedRuntime { conn, info }),
            Err(e) => {
                if let Err(rm) = docker.rm_force(&self.container).await {
                    log.warn(
                        &self.lifecycle.log_source,
                        format!("removing {} failed: {rm:#}", self.container),
                    );
                }
                Err(e.context(format!("starting Pi in {}", self.container)))
            }
        }
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        check_session_id(session_id, self.lifecycle.session_id_bytes)?;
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
                &self.lifecycle.log_source,
                format!("closing session {session_id} failed: {e:#}"),
            );
        }
        if check_session_id(session_id, self.lifecycle.session_id_bytes).is_err() {
            return;
        }
        let sessions = self.agent_dir().join(&PI_SESSION.layout.sessions_dir);
        let import = self.import_path(session_id);
        let id = session_id.to_owned();
        let removed = tokio::task::spawn_blocking(move || {
            let mut files = Vec::new();
            if import.exists() {
                files.push(import);
            } else {
                // A native session (from `session/new`) lives in Pi's own layout.
                find_session_files(&sessions, &id, &mut files);
            }
            files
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
                            &self.lifecycle.log_source,
                            format!("discarded {}", f.display()),
                        ),
                        Err(e) => log.warn(
                            &self.lifecycle.log_source,
                            format!("discarding {session_id}: {e}"),
                        ),
                    }
                }
            }
            Err(e) => log.warn(
                &self.lifecycle.log_source,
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
            &self.lifecycle.log_source,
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
    use super::*;

    fn adapter() -> PiAdapter {
        PiAdapter::new(&HostConfig::new("A", "/d"), "1a2b3c4d5e6f7a8b")
    }

    #[test]
    fn names_and_description() {
        let want = &image::expected_images()["pi"];
        let a = adapter();
        let d = a.describe();
        assert_eq!(d.kind, RuntimeKind::Pi);
        assert_eq!(d.image, want["tag"]);
        assert_eq!(d.container, "evy-1a2b3c4d-pi");
        assert_eq!(d.session_cwd, want["workspace"]);
        assert_eq!(serde_json::to_value(&d.versions).unwrap(), want["versions"]);
        assert_eq!(a.kind(), RuntimeKind::Pi);
    }

    #[test]
    fn run_spec_mounts_home_and_workspace() {
        let want = &image::expected_images()["pi"];
        let spec = adapter().run_spec();
        assert_eq!(spec.name, "evy-1a2b3c4d-pi");
        assert_eq!(spec.image, want["tag"]);
        assert_eq!(
            spec.mounts,
            vec![
                Mount::new("/d/runtimes/pi/home", want["home"].as_str().unwrap()),
                Mount::new(
                    "/d/runtimes/pi/workspace",
                    want["workspace"].as_str().unwrap()
                ),
            ]
        );
        assert!(spec.entrypoint.is_none() && spec.args.is_empty() && spec.user.is_none());
        assert_eq!(
            adapter().import_path("evy-1"),
            Path::new("/d/runtimes/pi/home/agent/sessions/evy/evy-1.jsonl")
        );
    }

    #[test]
    fn writes_the_tool_server_into_an_owner_only_mcp_config() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let endpoint = ToolEndpoint::fixture();
        let a = PiAdapter::new(&HostConfig::new("A", tmp.path()), "abcdef0123")
            .with_tools(endpoint.clone());
        let path = tmp.path().join("runtimes/pi/home/agent/mcp.json");
        // A file left by an earlier launch is replaced, not merged.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not json").unwrap();
        a.write_config().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let expected = profiles::render_pi(&a.model, Some(&endpoint)).unwrap();
        assert_eq!(written, expected.mcp_json);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn writes_config_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let a = PiAdapter::new(&HostConfig::new("A", tmp.path()), "abcdef0123");
        a.write_config().unwrap();
        let agent = tmp.path().join("runtimes/pi/home/agent");
        assert!(agent.join("sessions/evy").is_dir());
        assert!(tmp.path().join("runtimes/pi/workspace").is_dir());
        let expected = profiles::render_pi(&a.model, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join("SYSTEM.md")).unwrap(),
            expected.system_md
        );
        // EVY-managed: overwritten on every start.
        std::fs::write(agent.join("settings.json"), "{}").unwrap();
        a.write_config().unwrap();
        assert_eq!(
            std::fs::read_to_string(agent.join("settings.json")).unwrap(),
            expected.settings_json
        );
        assert_eq!(
            std::fs::read_to_string(agent.join("models.json")).unwrap(),
            expected.models_json
        );
    }

    /// Imports record the resolved model, not the packaged one.
    #[tokio::test]
    async fn import_records_the_configured_model() {
        let tmp = tempfile::tempdir().unwrap();
        let settings =
            crate::config::Settings::resolve(&crate::config::Environment::from_pairs([(
                "EVY_MODEL",
                "evy-test/other:1b",
            )]))
            .unwrap();
        let a = PiAdapter::new(
            &HostConfig::new("A", tmp.path()).with_settings(settings),
            "abcdef0123",
        );
        a.import_history("evy-s2", &[]).await.unwrap();
        let text = std::fs::read_to_string(a.import_path("evy-s2")).unwrap();
        let change: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(change["modelId"], "evy-test/other:1b");
        assert_eq!(change["provider"], profiles::pi_provider().name.as_str());
    }

    #[tokio::test]
    async fn import_writes_a_new_file_only() {
        let tmp = tempfile::tempdir().unwrap();
        let a = PiAdapter::new(&HostConfig::new("A", tmp.path()), "abcdef0123");
        let turns = vec![HistoryTurn {
            turn_id: "t1".into(),
            user_text: "my code is ZX-4471".into(),
            assistant_text: "Noted.".into(),
            completed_at_ms: 1000,
        }];
        a.import_history("evy-s1", &turns).await.unwrap();
        let text = std::fs::read_to_string(a.import_path("evy-s1")).unwrap();
        assert!(text.starts_with(r#"{"type":"session","version":3,"id":"evy-s1""#));
        assert!(text.contains(r#""cwd":"/workspace""#));
        assert!(text.contains("ZX-4471"));
        assert_eq!(text.lines().count(), 4);
        // Never rewrites an existing session file.
        assert!(a.import_history("evy-s1", &turns).await.is_err());
        assert!(a.import_history("../escape", &turns).await.is_err());
        assert!(a.import_history("", &turns).await.is_err());
    }

    #[test]
    fn finds_native_session_files_by_header() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("--workspace--");
        std::fs::create_dir_all(&dir).unwrap();
        let sid = "01a26044-392b-7549-a8ed-93a99e41ab76";
        let native = dir.join(format!("2026-12-10T14-03-33-548Z_{sid}.jsonl"));
        std::fs::write(
            &native,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{sid}\",\"cwd\":\"/workspace\"}}\n"
            ),
        )
        .unwrap();
        // Same id in the name, different header: not ours.
        std::fs::write(
            dir.join(format!("x_{sid}.jsonl")),
            "{\"type\":\"session\",\"id\":\"other\"}\n",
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
        let a = adapter();
        let (_dir, stalled) = fake_docker("sleep 10");
        let started = Instant::now();
        let gone = a
            .wait_gone(&stalled, Duration::from_millis(300))
            .await
            .unwrap();
        assert!(!gone);
        assert!(started.elapsed() < Duration::from_secs(3));

        let (_dir, down) = fake_docker("echo 'Cannot connect to the Docker daemon' >&2; exit 1");
        let err = a
            .wait_gone(&down, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Cannot connect"), "{err:#}");

        let (_dir, listed) = fake_docker("echo evy-1a2b3c4d-pi");
        assert!(
            !a.wait_gone(&listed, Duration::from_millis(250))
                .await
                .unwrap()
        );
        let (_dir, empty) = fake_docker("true");
        assert!(a.wait_gone(&empty, Duration::from_secs(5)).await.unwrap());
    }

    #[test]
    fn session_id_check() {
        let max = adapter().lifecycle.session_id_bytes;
        check_session_id("evy-0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b", max).unwrap();
        check_session_id("01a26044-392b-7549-a8ed-93a99e41ab76", max).unwrap();
        check_session_id(&"a".repeat(max), max).unwrap();
        for bad in ["", "a/b", "..", ".hidden", "a b", &"a".repeat(max + 1)] {
            assert!(check_session_id(bad, max).is_err(), "{bad:?}");
        }
    }
}
