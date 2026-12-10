//! Hermes adapter: slim Hermes v1.0.0 image, long-lived gateway container plus a disposable
//! `hermes -p evy acp` process per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build [`IMAGE_TAG`] from [`DOCKERFILE`] if missing; write `<hermes-data>/profiles/evy/config.yaml` from [`CONFIG_YAML`]; create the workspace |
//! | `start` | `docker rm -f <name>`; `docker run -d --name <name> -v <hermes-data>:/data -v <workspace>:/workspace <image>`; then retry (≤ 60 s) spawning `docker exec -i -w /workspace <name> hermes -p evy acp` until `initialize` **and** `session/list` succeed (`hermes gateway status` can exit 0 while the gateway is down) |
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
    container_name,
};

pub const IMAGE_TAG: &str = "evy-runtime-hermes:1.0.0-2e0157dd";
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
}

impl HermesAdapter {
    /// `host_id` names the container (`evy-<first 8 chars>-hermes`). Never fails: Docker is located
    /// lazily, so a missing Docker shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig, host_id: &str) -> Self {
        HermesAdapter {
            layout: config.layout(),
            container: container_name(host_id, RuntimeKind::Hermes),
        }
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
        let profile = profile_dir(&self.layout.hermes_data());
        std::fs::create_dir_all(&profile)
            .with_context(|| format!("creating {}", profile.display()))?;
        write_atomically(&profile.join("config.yaml"), render_config().as_bytes())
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
        let docker = Docker::locate()?;
        docker
            .stop(&self.container, STOP_TIMEOUT_SECS)
            .await
            .with_context(|| format!("stopping {}", self.container))?;
        docker.rm_force(&self.container).await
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
        docker.rm_force(&self.container).await?;
        let started = Instant::now();
        docker.run_detached(&self.run_spec()).await?;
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
        check_session_id(session_id)?;
        let docker = Docker::locate()?;
        let dir = self.layout.hermes_data().join(IMPORT_DIR);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let file = dir.join(format!("{session_id}.json"));
        let spec = import_spec(session_id, turns);
        let bytes = serde_json::to_vec(&spec).context("encoding the Hermes import")?;
        write_atomically(&file, &bytes)?;

        let result = docker
            .exec_capture(
                &self.container,
                &import_exec_spec(session_id),
                Some(IMPORT_SCRIPT.as_bytes()),
            )
            .await;
        let _ = std::fs::remove_file(&file);
        result?
            .check(&format!("Hermes import of session {session_id}"))
            .map(|_| ())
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

fn profile_dir(hermes_data: &Path) -> PathBuf {
    hermes_data.join("profiles").join(PROFILE)
}

/// The EVY-managed `profiles/evy/config.yaml`.
pub fn render_config() -> String {
    CONFIG_YAML.to_string()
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

/// Write `bytes` to a temp file next to `path`, then rename it over `path`.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", path.display()))?
        .to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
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
        assert_eq!(d.image, "evy-runtime-hermes:1.0.0-2e0157dd");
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
        let yaml = render_config();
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
    fn write_files_creates_mounts_and_overwrites_the_config() {
        let tmp = tempfile::tempdir().unwrap();
        let a = adapter(tmp.path());
        a.write_files().unwrap();
        assert!(tmp.path().join("runtimes/hermes/workspace").is_dir());
        assert_eq!(
            std::fs::read_to_string(a.config_path()).unwrap(),
            render_config()
        );
        std::fs::write(a.config_path(), "model: {}\n").unwrap();
        a.write_files().unwrap();
        assert_eq!(
            std::fs::read_to_string(a.config_path()).unwrap(),
            render_config()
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

    #[test]
    fn session_ids_are_checked() {
        for ok in ["evy-0193b7a2-4c1d-7e00-8000-000000000000", "a_b.c"] {
            check_session_id(ok).unwrap();
        }
        for bad in ["", "../x", ".hidden", "a/b", "a b", "a\nb"] {
            assert!(check_session_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn import_script_reads_a_file_and_never_renames() {
        assert!(IMPORT_SCRIPT.contains("IMPORT_FILE"));
        assert!(!IMPORT_SCRIPT.contains("IMPORT_JSON"));
        assert!(!IMPORT_SCRIPT.contains("\"rename\""));
    }
}
