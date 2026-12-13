//! Hermes adapter: slim Hermes v1.0.0 image, long-lived gateway container plus a disposable
//! `hermes -p evy acp` process per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build the [`image::hermes`] tag from its Dockerfile template and inputs if missing; render `<hermes-data>/profiles/evy/config.yaml` from `config/runtimes/hermes/config.yaml` and the settings; create the workspace |
//! | `start` | `docker stop -t 10 <name>`, then `docker rm -f` (a gateway left by a dead ACP process may still own a turn); `docker run -d --name <name> --mount type=bind,source=<hermes-data>,target=/data --mount type=bind,source=<workspace>,target=/workspace <image>` (if that fails, `stop` again); then retry (≤ 60 s) spawning `docker exec -i -w /workspace <name> hermes -p evy acp` until `initialize` **and** `session/list` succeed (`hermes gateway status` can exit 0 while the gateway is down) |
//! | `import_history` | write JSON to `<hermes-data>/evy-import/<session_id>.json`; `docker exec -i -e HERMES_HOME=/data/profiles/evy -e PYTHONPATH=/opt/hermes -e IMPORT_FILE=/data/evy-import/<session_id>.json <name> /opt/hermes/.venv/bin/python -` with [`IMPORT_SCRIPT`] on stdin; delete the JSON. No rename call: titles stay in EVY |
//! | `discard_session` | nothing (old sessions stay in the profile) |
//! | `stop` | `docker stop -t 10 <name>`, then `docker rm -f` |
//!
//! Facts: the gateway (not `hermes acp`) owns `state.db` and runs turns, so closing the ACP
//! process's stdin does **not** cancel a turn. Re-importing an existing session id fails with
//! `revision_conflict` (the engine always passes a fresh id). Never write `state.db` directly.
//! Never hard-kill mid-turn (the session blocks for minutes behind a stale lock): `session/cancel`
//! and wait, close stdin, then `docker stop`. Do not use `docker run -i <image> acp` (startup text
//! pollutes stdout). Capabilities: `loadSession`, `sessionCapabilities: {fork, list, resume}`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{
    AcpSettings, DataLayout, DockerSettings, HermesLifecycle, HostConfig, ModelSettings,
};
use crate::contracts::{HERMES_SESSION, fill};
use crate::runtime::docker::{Docker, ExecSpec, Mount, RunSpec};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name, image, profiles, write_atomic, write_atomic_private,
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
        }
    }

    pub(crate) fn with_tools(mut self, tools: ToolEndpoint) -> Self {
        self.tools = Some(tools);
        self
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
    fn write_files(&self) -> Result<()> {
        let workspace = self.layout.hermes_workspace();
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("creating {}", workspace.display()))?;
        let config = profiles::render_hermes(&self.model, self.tools.as_ref())?;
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
    async fn run_gateway(&self, docker: &Docker, log: &LogSink) -> Result<()> {
        let Err(error) = docker.run_detached(&self.run_spec()).await else {
            return Ok(());
        };
        if let Err(e) = self.stop_with(docker).await {
            log.warn(
                &self.lifecycle.log_source,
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
        let image = image::hermes();
        if !docker.image_exists(&image.tag).await? {
            progress.report("building the Hermes image…");
            docker
                .build_from_stdin(&image.tag, &image.dockerfile, &image.build_args, progress)
                .await?;
        }
        progress.report("writing Hermes config…");
        self.write_files()
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        let docker = Docker::locate(&self.docker)?;
        // `prepare` normally wrote these already; make sure the mounts exist either way.
        self.write_files()?;
        // A supervised restart can find the gateway still running a turn (only the ACP process
        // died): stop it gracefully so it releases its session locks.
        self.stop_container().await?;
        let started = Instant::now();
        self.run_gateway(&docker, &log).await?;
        log.info(
            &self.lifecycle.log_source,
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
                        &self.lifecycle.log_source,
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
                &self.lifecycle.log_source,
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
        check_session_id(session_id, self.lifecycle.session_id_bytes)?;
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

    fn run_spec(&self) -> RunSpec {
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

/// Session ids become file names and env values: keep them to a safe alphabet.
fn check_session_id(session_id: &str, max_bytes: usize) -> Result<()> {
    let ok = !session_id.is_empty()
        && session_id.len() <= max_bytes
        && !session_id.starts_with('.')
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("unsupported Hermes session id {session_id:?}");
    }
    Ok(())
}

/// The import script's input: one user and one assistant message per turn, in order, and the
/// gateway call that imports them (`import` in `config/contracts/hermes-session.json`).
pub fn import_spec(session_id: &str, turns: &[HistoryTurn]) -> Value {
    let roles = &HERMES_SESSION.roles;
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
    use super::*;

    fn adapter(root: &Path) -> HermesAdapter {
        HermesAdapter::new(&HostConfig::new("A", root), "1a2b3c4d5e6f7a8b")
    }

    fn turn(id: &str, user: &str, assistant: &str, at: i64) -> HistoryTurn {
        HistoryTurn {
            turn_id: id.into(),
            user_text: user.into(),
            assistant_text: assistant.into(),
            completed_at_ms: at,
        }
    }

    #[test]
    fn names_and_description() {
        let a = adapter(Path::new("/d"));
        assert_eq!(a.container(), "evy-1a2b3c4d-hermes");
        let want = &image::expected_images()["hermes"];
        let d = a.describe();
        assert_eq!(d.kind, RuntimeKind::Hermes);
        assert_eq!(d.image, want["tag"]);
        assert_eq!(d.container, "evy-1a2b3c4d-hermes");
        assert_eq!(d.session_cwd, want["workspace"]);
        assert_eq!(serde_json::to_value(&d.versions).unwrap(), want["versions"]);
        assert_eq!(
            a.config_path(),
            Path::new("/d/runtimes/hermes/data/profiles/evy/config.yaml")
        );
    }

    #[test]
    fn write_files_adds_the_tool_server_to_an_owner_only_config() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let endpoint = ToolEndpoint::fixture();
        let a = adapter(tmp.path()).with_tools(endpoint.clone());
        a.write_files().unwrap();
        let yaml = std::fs::read_to_string(a.config_path()).unwrap();
        assert_eq!(
            yaml,
            profiles::render_hermes(&a.model, Some(&endpoint)).unwrap()
        );
        let mode = a.config_path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // A new launch's credential replaces the previous one.
        let rotated = ToolEndpoint::rotated_fixture();
        let a = adapter(tmp.path()).with_tools(rotated.clone());
        a.write_files().unwrap();
        let yaml = std::fs::read_to_string(a.config_path()).unwrap();
        assert!(!yaml.contains(&endpoint.authorization()));
        assert!(yaml.contains(&rotated.authorization()));
    }

    #[test]
    fn write_files_creates_mounts_and_overwrites_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let expected = profiles::render_hermes(&a.model, None).unwrap();
        a.write_files().unwrap();
        assert!(tmp.path().join("runtimes/hermes/workspace").is_dir());
        assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
        std::fs::write(a.config_path(), "model: {}\n").unwrap();
        a.write_files().unwrap();
        assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
        // No temp file left behind.
        let names: Vec<_> = std::fs::read_dir(a.config_path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["config.yaml"]);
    }

    #[test]
    fn import_spec_alternates_roles_in_order() {
        let turns = [
            turn(
                "t1",
                "my ferry booking code is ZX-4471",
                "Noted.",
                1_796_995_805_042,
            ),
            turn("t2", "thanks", "You're welcome.", 1_796_995_806_000),
        ];
        let spec = import_spec("evy-abc", &turns);
        assert_eq!(spec["session_id"], "evy-abc");
        assert_eq!(spec["cwd"], "/workspace");
        assert_eq!(spec["source"], "acp");
        let msgs = spec["turns"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        let roles: Vec<_> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
        let contents: Vec<_> = msgs
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            contents,
            [
                "my ferry booking code is ZX-4471",
                "Noted.",
                "thanks",
                "You're welcome."
            ]
        );
        // Float epoch seconds from the turn's completion time.
        assert_eq!(msgs[0]["timestamp"].as_f64().unwrap(), 1_796_995_805.042);
        assert_eq!(msgs[1]["timestamp"].as_f64().unwrap(), 1_796_995_805.042);
        assert_eq!(msgs[2]["timestamp"].as_f64().unwrap(), 1_796_995_806.0);
        assert!(
            import_spec("evy-x", &[])["turns"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn message_uids_are_deterministic_unique_and_hermes_shaped() {
        let turns = [turn("t1", "a", "b", 1), turn("t2", "c", "d", 2)];
        let first = import_spec("evy-1", &turns);
        let second = import_spec("evy-2", &turns);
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
        assert_eq!(unique.len(), 4);
        for uid in uids(&first) {
            assert_eq!(uid.len(), 32);
            assert!(
                uid.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
        }
        assert_eq!(uids(&first)[0], message_uid("t1", "user"));
        assert_ne!(message_uid("t1", "user"), message_uid("t1", "assistant"));
    }

    #[test]
    fn exec_specs() {
        let acp = acp_exec_spec();
        assert!(acp.interactive);
        assert_eq!(acp.workdir.as_deref(), Some("/workspace"));
        assert_eq!(acp.args, ["hermes", "-p", "evy", "acp"]);
        assert_eq!(acp.user, None);

        let import = import_exec_spec("evy-0193", Duration::from_millis(7));
        assert_eq!(
            import.env,
            vec![
                ("HERMES_HOME".to_string(), "/data/profiles/evy".to_string()),
                ("PYTHONPATH".to_string(), "/opt/hermes".to_string()),
            ]
        );
        assert_eq!(
            import.args,
            [
                "/opt/hermes/.venv/bin/python",
                "-",
                "/data/evy-import/evy-0193.json"
            ]
        );
        assert_eq!(import.timeout, Some(Duration::from_millis(7)));
    }

    #[test]
    fn run_spec_mounts_data_and_workspace() {
        let a = adapter(Path::new("/d"));
        let spec = a.run_spec();
        assert_eq!(spec.name, "evy-1a2b3c4d-hermes");
        assert_eq!(spec.image, image::expected_images()["hermes"]["tag"]);
        assert_eq!(
            spec.mounts,
            vec![
                Mount::new("/d/runtimes/hermes/data", "/data"),
                Mount::new("/d/runtimes/hermes/workspace", "/workspace"),
            ]
        );
        assert_eq!(spec.entrypoint, None);
        assert_eq!(spec.user, None);
        assert!(spec.args.is_empty());
    }

    /// The staging file is removed after the import, and also when the import is dropped
    /// mid-way (quitting aborts it).
    #[tokio::test]
    async fn the_staging_file_never_outlives_the_import() {
        use crate::runtime::docker::tests::fake_docker;
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        let turns = [turn("t1", "my code is ZX-4471", "Noted.", 1)];
        let staging = |id: &str| a.import_file(id);

        // The fake `docker exec` saves the staging file it was handed, then succeeds.
        let seen = tmp.path().join("seen.json");
        let (_dir, ok) = fake_docker(&format!(
            "cat > /dev/null; cp '{}' '{}'",
            staging("evy-ok").display(),
            seen.display()
        ));
        a.import_with(&ok, "evy-ok", &turns).await.unwrap();
        assert!(std::fs::read_to_string(&seen).unwrap().contains("ZX-4471"));
        assert!(!staging("evy-ok").exists());

        let (_dir, fails) = fake_docker("cat > /dev/null; echo boom >&2; exit 1");
        let err = a.import_with(&fails, "evy-fail", &turns).await.unwrap_err();
        assert!(err.to_string().contains("boom"), "{err:#}");
        assert!(!staging("evy-fail").exists());

        let (_dir, stalled) = fake_docker("sleep 10");
        let mut import = Box::pin(a.import_with(&stalled, "evy-slow", &turns));
        let path = staging("evy-slow");
        tokio::select! {
            _ = &mut import => panic!("the stalled import finished"),
            _ = async {
                while !path.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(path.exists(), "staged while the import runs");
        drop(import);
        assert!(!path.exists());
    }

    /// A failed `docker run -d` (a timed-out client may have left the gateway running) stops the
    /// container gracefully and keeps the run's error, even when that cleanup fails too.
    #[tokio::test]
    async fn a_failed_gateway_run_stops_the_container_and_keeps_its_error() {
        use crate::runtime::docker::tests::{calls, fake_docker};
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());

        let (dir, docker) = fake_docker(
            r#"case "$1" in
  run) echo 'run went wrong' >&2; exit 125 ;;
esac"#,
        );
        let err = a
            .run_gateway(&docker, &LogSink::discard())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("run went wrong"), "{err:#}");
        let argv = calls(&dir);
        assert!(
            argv[0].starts_with("run -d --name evy-1a2b3c4d-hermes"),
            "{argv:?}"
        );
        assert_eq!(
            argv[1..],
            [
                "stop -t 10 evy-1a2b3c4d-hermes",
                "rm -f evy-1a2b3c4d-hermes"
            ]
        );

        let (dir, docker) = fake_docker(
            r#"case "$1" in
  run) echo 'run went wrong' >&2; exit 125 ;;
  stop) echo 'stop went wrong' >&2; exit 1 ;;
esac"#,
        );
        let (log, mut lines) = LogSink::channel();
        let err = a.run_gateway(&docker, &log).await.unwrap_err();
        assert!(err.to_string().contains("run went wrong"), "{err:#}");
        assert!(!format!("{err:#}").contains("stop went wrong"), "{err:#}");
        let warning = lines.try_recv().unwrap();
        assert!(warning.message.contains("stop went wrong"), "{warning:?}");
        // Never a hard kill: no `rm -f` while the graceful stop has not succeeded.
        assert_eq!(calls(&dir)[1..], ["stop -t 10 evy-1a2b3c4d-hermes"]);
    }

    #[test]
    fn session_ids_are_checked() {
        let max = adapter(Path::new("/d")).lifecycle.session_id_bytes;
        for ok in [
            "evy-0193b7a2-4c1d-7e00-8000-000000000000",
            "a_b.c",
            &"a".repeat(max),
        ] {
            check_session_id(ok, max).unwrap();
        }
        for bad in [
            "",
            "../x",
            ".hidden",
            "a/b",
            "a b",
            "a\nb",
            &"a".repeat(max + 1),
        ] {
            assert!(check_session_id(bad, max).is_err(), "{bad:?}");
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
        let import = import_exec_spec(session_id, Duration::from_secs(1));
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
}
