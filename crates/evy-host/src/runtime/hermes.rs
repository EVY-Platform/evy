//! Hermes adapter (owner: Task 9): slim Hermes v1.0.0 image, long-lived gateway container plus a
//! disposable `hermes -p evy acp` process per ACP connection.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build [`IMAGE_TAG`] from [`DOCKERFILE`] if missing; write `<hermes-data>/profiles/evy/config.yaml` from [`CONFIG_YAML`] |
//! | `start` | `docker rm -f <name>`; `docker run -d --name <name> -v <hermes-data>:/data -v <workspace>:/workspace <image>`; then retry (≤ 60 s) spawning `docker exec -i -w /workspace <name> hermes -p evy acp` until `initialize` **and** `session/list` succeed (`hermes gateway status` can exit 0 while the gateway is down) |
//! | `import_history` | write JSON to `<hermes-data>/evy-import/<session_id>.json`; `docker exec -i -e HERMES_HOME=/data/profiles/evy -e PYTHONPATH=/opt/hermes -e IMPORT_FILE=/data/evy-import/<session_id>.json <name> /opt/hermes/.venv/bin/python -` with [`IMPORT_SCRIPT`] on stdin. No rename call: titles stay in EVY |
//! | `discard_session` | nothing (old sessions stay in the profile) |
//! | `stop` | `docker stop -t 10 <name>`, then `docker rm -f` |
//!
//! Facts: re-importing an existing session id fails with `revision_conflict` (the engine always
//! passes a fresh id). Never write `state.db` directly. Never hard-kill mid-turn (the session
//! blocks for minutes behind a stale lock): `session/cancel` and wait, close stdin, then
//! `docker stop`. Do not use `docker run -i <image> acp` (startup text pollutes stdout).
//! Capabilities: `loadSession`, `sessionCapabilities: {fork, list, resume}`.

#![allow(unused_variables, dead_code)] // stub: remove when implemented

use std::collections::BTreeMap;

use anyhow::Result;
use async_trait::async_trait;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::config::{DataLayout, HostConfig};
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
    container_name,
};

pub const IMAGE_TAG: &str = "evy-runtime-hermes:1.0.0-2e0157dd";
pub const HERMES_VERSION: &str = "1.0.0";
pub const HERMES_COMMIT: &str = "2e0157dd";
/// Container path of the session cwd and workspace mount.
pub const WORKSPACE: &str = "/workspace";

pub const DOCKERFILE: &str = include_str!("../../../../runtimes/hermes/Dockerfile");
pub const CONFIG_YAML: &str = include_str!("../../../../runtimes/hermes/config.yaml");
pub const IMPORT_SCRIPT: &str = include_str!("../../../../runtimes/hermes/import_session.py");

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
        todo!("Task 9")
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        todo!("Task 9")
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        todo!("Task 9")
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        todo!("Task 9")
    }

    async fn stop(&self) -> Result<()> {
        todo!("Task 9")
    }

    async fn cleanup(&self) -> Result<()> {
        todo!("Task 9")
    }
}
