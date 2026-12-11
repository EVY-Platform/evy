//! Hermes adapter: slim Hermes v1.0.0 image, long-lived gateway container plus a disposable
//! `hermes -p evy acp` process per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build [`IMAGE_TAG`] from [`DOCKERFILE`] if missing; write `<hermes-data>/profiles/evy/config.yaml` from [`CONFIG_YAML`]; create the workspace |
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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{DataLayout, HostConfig};
use crate::runtime::docker::{Docker, ExecSpec, Mount, RunSpec};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name, write_atomic, write_atomic_private,
};
use crate::tools::{SERVER_NAME, ToolEndpoint};

pub const IMAGE_TAG: &str = "evy-runtime-hermes:1.0.0-2e0157dd-mcp";
pub const HERMES_VERSION: &str = "1.0.0";
pub const HERMES_COMMIT: &str = "2e0157dd";
/// Container path of the session cwd and workspace mount.
pub const WORKSPACE: &str = "/workspace";
/// Container path of the Hermes data mount (`HERMES_HOME` of the gateway).
pub const DATA: &str = "/data";
/// The Hermes profile EVY uses.
pub const PROFILE: &str = "evy";

pub const DOCKERFILE: &str = include_str!("../../../../runtimes/hermes/Dockerfile");
pub const CONFIG_YAML: &str = include_str!("../../../../runtimes/hermes/config.yaml");
pub const IMPORT_SCRIPT: &str = include_str!("../../../../runtimes/hermes/import_session.py");

/// How long `start` keeps retrying until ACP answers `initialize` and `session/list`.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// Pause between readiness attempts.
const READY_RETRY: Duration = Duration::from_millis(500);
/// How long a failed readiness attempt's ACP process gets to exit after stdin closes.
const PROBE_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// `docker stop -t` (graceful: the gateway gets SIGTERM and releases its session locks).
const STOP_TIMEOUT_SECS: u32 = 10;
/// Upper bound for one history import (the script talks to the gateway over its socket).
const IMPORT_TIMEOUT: Duration = Duration::from_secs(120);
/// Directory under the data dir (and `/data`) where import files are dropped.
const IMPORT_DIR: &str = "evy-import";

const SRC: &str = "hermes";

pub struct HermesAdapter {
    layout: DataLayout,
    container: String,
    tools: Option<ToolEndpoint>,
}

impl HermesAdapter {
    /// `host_id` names the container (`evy-<first 8 chars>-hermes`). Never fails: Docker is located
    /// lazily, so a missing Docker shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig, host_id: &str) -> Self {
        HermesAdapter {
            layout: config.layout(),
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
        profile_dir(&self.layout.hermes_data()).join("config.yaml")
    }

    /// Write the EVY-managed profile config and create the mount directories. Overwrites the
    /// config every time, so EVY's settings always win.
    fn write_files(&self) -> Result<()> {
        let workspace = self.layout.hermes_workspace();
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("creating {}", workspace.display()))?;
        if let Some(tools) = &self.tools {
            // JSON's inline map syntax is valid YAML and quotes the URL and header value.
            let servers = json!({SERVER_NAME: {
                "url": tools.url(),
                // The gateway multiplexes the EVY profile, which cannot inherit a custom token
                // from its launch environment. This local-only file is owner-readable.
                "headers": {"Authorization": tools.authorization()},
            }});
            let config = CONFIG_YAML.replace("  acp: []\n", &format!("  acp: [{SERVER_NAME}]\n"));
            let config = format!("{config}\nmcp_servers: {servers}\n");
            write_atomic_private(&self.config_path(), config.as_bytes())
        } else {
            write_atomic(&self.config_path(), CONFIG_YAML.as_bytes())
        }
    }

    /// One readiness attempt: spawn `hermes -p evy acp` and require `session/list` to answer.
    async fn connect(&self, docker: &Docker, log: &LogSink) -> Result<StartedRuntime> {
        let cmd = docker.exec_command(&self.container, &acp_exec_spec());
        let (conn, info) = AcpConnection::spawn(cmd, log.clone()).await?;
        match conn.list_sessions().await {
            Ok(_) => Ok(StartedRuntime { conn, info }),
            Err(e) => {
                conn.shutdown(PROBE_SHUTDOWN_GRACE).await;
                Err(e)
            }
        }
    }

    /// `docker stop -t 10` (graceful), then `docker rm -f`. Both tolerate a missing container.
    async fn stop_container(&self) -> Result<()> {
        self.stop_with(&Docker::locate()?).await
    }

    /// [`HermesAdapter::stop_container`] with a given `docker`.
    async fn stop_with(&self, docker: &Docker) -> Result<()> {
        docker
            .stop(&self.container, STOP_TIMEOUT_SECS)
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
                SRC,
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
        RuntimeDescription {
            kind: RuntimeKind::Hermes,
            image: IMAGE_TAG.to_string(),
            container: self.container.clone(),
            session_cwd: WORKSPACE.to_string(),
            versions: BTreeMap::from([
                ("hermes".to_string(), HERMES_VERSION.to_string()),
                ("commit".to_string(), HERMES_COMMIT.to_string()),
            ]),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking Docker…");
        let docker = Docker::locate()?;
        if !docker.image_exists(IMAGE_TAG).await? {
            progress.report("building the Hermes image…");
            docker
                .build_from_stdin(IMAGE_TAG, DOCKERFILE, progress)
                .await?;
        }
        progress.report("writing Hermes config…");
        self.write_files()
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        let docker = Docker::locate()?;
        // `prepare` normally wrote these already; make sure the mounts exist either way.
        self.write_files()?;
        // A supervised restart can find the gateway still running a turn (only the ACP process
        // died): stop it gracefully so it releases its session locks.
        self.stop_container().await?;
        let started = Instant::now();
        self.run_gateway(&docker, &log).await?;
        log.info(
            SRC,
            format!("started {} (gateway); waiting for ACP", self.container),
        );

        let deadline = started + READY_TIMEOUT;
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt = tokio::time::timeout(remaining, self.connect(&docker, &log)).await;
            let error = match attempt {
                Ok(Ok(started_runtime)) => {
                    log.info(
                        SRC,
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
            if Instant::now() + READY_RETRY >= deadline {
                // Leave nothing half-started behind.
                let _ = self.stop_container().await;
                bail!(
                    "Hermes did not become ready within {}s ({attempts} attempts): {error:#}",
                    READY_TIMEOUT.as_secs()
                );
            }
            log.debug(
                SRC,
                format!("ACP not ready yet (attempt {attempts}): {error:#}"),
            );
            tokio::time::sleep(READY_RETRY).await;
        }
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        self.import_with(&Docker::locate()?, session_id, turns)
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
        check_session_id(session_id)?;
        let file = self.import_file(session_id);
        let spec = import_spec(session_id, turns);
        let bytes = serde_json::to_vec(&spec).context("encoding the Hermes import")?;
        write_atomic(&file, &bytes)?;
        let _staged = RemoveOnDrop(file);

        docker
            .exec_capture(
                &self.container,
                &import_exec_spec(session_id),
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
            .join(IMPORT_DIR)
            .join(format!("{session_id}.json"))
    }

    fn run_spec(&self) -> RunSpec {
        RunSpec {
            name: self.container.clone(),
            image: IMAGE_TAG.to_string(),
            mounts: vec![
                Mount::new(self.layout.hermes_data(), DATA),
                Mount::new(self.layout.hermes_workspace(), WORKSPACE),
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
    hermes_data.join("profiles").join(PROFILE)
}

/// `docker exec -i -w /workspace <name> hermes -p evy acp`.
fn acp_exec_spec() -> ExecSpec {
    ExecSpec {
        interactive: true,
        workdir: Some(WORKSPACE.to_string()),
        args: ["hermes", "-p", PROFILE, "acp"].map(String::from).to_vec(),
        ..ExecSpec::default()
    }
}

/// The import script run with `python -` (script on stdin) against the profile.
fn import_exec_spec(session_id: &str) -> ExecSpec {
    ExecSpec {
        interactive: true,
        env: vec![
            ("HERMES_HOME".into(), format!("{DATA}/profiles/{PROFILE}")),
            ("PYTHONPATH".into(), "/opt/hermes".into()),
            (
                "IMPORT_FILE".into(),
                format!("{DATA}/{IMPORT_DIR}/{session_id}.json"),
            ),
        ],
        timeout: Some(IMPORT_TIMEOUT),
        args: ["/opt/hermes/.venv/bin/python", "-"]
            .map(String::from)
            .to_vec(),
        ..ExecSpec::default()
    }
}

/// Session ids become file names and env values: keep them to a safe alphabet.
fn check_session_id(session_id: &str) -> Result<()> {
    let ok = !session_id.is_empty()
        && session_id.len() <= 128
        && !session_id.starts_with('.')
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("unsupported Hermes session id {session_id:?}");
    }
    Ok(())
}

/// The import script's input: one user and one assistant message per turn, in order.
pub fn import_spec(session_id: &str, turns: &[HistoryTurn]) -> Value {
    let messages: Vec<Value> = turns
        .iter()
        .flat_map(|t| {
            let ts = t.completed_at_ms as f64 / 1000.0;
            [
                json!({
                    "role": "user",
                    "content": t.user_text,
                    "message_uid": message_uid(&t.turn_id, "user"),
                    "timestamp": ts,
                }),
                json!({
                    "role": "assistant",
                    "content": t.assistant_text,
                    "message_uid": message_uid(&t.turn_id, "assistant"),
                    "timestamp": ts,
                }),
            ]
        })
        .collect();
    json!({
        "session_id": session_id,
        "cwd": WORKSPACE,
        "source": "acp",
        "turns": messages,
    })
}

/// A Hermes-shaped message uid (32 lowercase hex chars) derived from the canonical turn id and the
/// role, so the same turn always imports with the same uids.
pub fn message_uid(turn_id: &str, role: &str) -> String {
    let digest = Sha256::digest(format!("evy:{turn_id}:{role}").as_bytes());
    hex::encode(&digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CONTEXT_LENGTH, MODEL_NAME};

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
        let d = a.describe();
        assert_eq!(d.kind, RuntimeKind::Hermes);
        assert_eq!(d.image, "evy-runtime-hermes:1.0.0-2e0157dd-mcp");
        assert_eq!(d.container, "evy-1a2b3c4d-hermes");
        assert_eq!(d.session_cwd, "/workspace");
        assert_eq!(d.versions["hermes"], "1.0.0");
        assert_eq!(d.versions["commit"], "2e0157dd");
        assert_eq!(
            a.config_path(),
            Path::new("/d/runtimes/hermes/data/profiles/evy/config.yaml")
        );
    }

    #[test]
    fn config_pins_the_local_model_without_tools_or_thinking() {
        let yaml = CONFIG_YAML;
        let line = |key: &str| {
            yaml.lines()
                .map(str::trim)
                .find(|l| l.starts_with(&format!("{key}:")))
                .map(|l| {
                    let v = l.split_once(':').unwrap().1;
                    v.split('#').next().unwrap().trim().to_string()
                })
                .unwrap_or_else(|| panic!("{key} missing from config.yaml"))
        };
        assert_eq!(line("provider"), "custom");
        assert_eq!(line("default"), MODEL_NAME);
        assert_eq!(line("base_url"), "http://host.docker.internal:11434/v1");
        // Hermes refuses a window below 64,000 tokens.
        assert_eq!(line("context_length"), CONTEXT_LENGTH.to_string());
        assert_eq!(line("ollama_num_ctx"), CONTEXT_LENGTH.to_string());
        assert_eq!(line("reasoning_effort"), "none");
        assert_eq!(line("acp"), "[]");
        assert_eq!(line("model_upgrade_enabled"), "false");
    }

    #[test]
    fn write_files_adds_the_tool_server_to_an_owner_only_config() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let endpoint = ToolEndpoint::fixture();
        let a = adapter(tmp.path()).with_tools(endpoint.clone());
        a.write_files().unwrap();
        let yaml = std::fs::read_to_string(a.config_path()).unwrap();
        // The ACP toolset must name the server, or Hermes hides its tools from the model.
        assert!(yaml.contains("\nplatform_toolsets:\n  acp: [evy-schedule]\n"));
        assert!(!yaml.contains("acp: []"));
        let servers = yaml.lines().last().unwrap().strip_prefix("mcp_servers: ");
        let servers: Value = serde_json::from_str(servers.unwrap()).unwrap();
        assert_eq!(
            servers,
            json!({"evy-schedule": {
                "url": endpoint.url(),
                "headers": {"Authorization": endpoint.authorization()},
            }})
        );
        let mode = a.config_path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn write_files_creates_mounts_and_overwrites_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        a.write_files().unwrap();
        assert!(tmp.path().join("runtimes/hermes/workspace").is_dir());
        assert_eq!(
            std::fs::read_to_string(a.config_path()).unwrap(),
            CONFIG_YAML
        );
        std::fs::write(a.config_path(), "model: {}\n").unwrap();
        a.write_files().unwrap();
        assert_eq!(
            std::fs::read_to_string(a.config_path()).unwrap(),
            CONFIG_YAML
        );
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

        let import = import_exec_spec("evy-0193");
        assert_eq!(
            import.env,
            vec![
                ("HERMES_HOME".to_string(), "/data/profiles/evy".to_string()),
                ("PYTHONPATH".to_string(), "/opt/hermes".to_string()),
                (
                    "IMPORT_FILE".to_string(),
                    "/data/evy-import/evy-0193.json".to_string()
                ),
            ]
        );
        assert_eq!(import.args, ["/opt/hermes/.venv/bin/python", "-"]);
        assert!(import.timeout.is_some());
    }

    #[test]
    fn run_spec_mounts_data_and_workspace() {
        let a = adapter(Path::new("/d"));
        let spec = a.run_spec();
        assert_eq!(spec.name, "evy-1a2b3c4d-hermes");
        assert_eq!(spec.image, IMAGE_TAG);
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
        for ok in ["evy-0193b7a2-4c1d-7e00-8000-000000000000", "a_b.c"] {
            check_session_id(ok).unwrap();
        }
        for bad in ["", "../x", ".hidden", "a/b", "a b", "a\nb"] {
            assert!(check_session_id(bad).is_err(), "{bad:?}");
        }
    }
}
