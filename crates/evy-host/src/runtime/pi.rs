//! Pi adapter (owner: Task 8): `@earendil-works/pi-coding-agent` + `pi-acp` in Docker.
//!
//! | | |
//! | --- | --- |
//! | `prepare` | build [`IMAGE_TAG`] from [`DOCKERFILE`] if missing; write `models.json`, `settings.json`, `SYSTEM.md` into `<pi-home>/agent/` (EVY-managed, overwritten each start) |
//! | `start` | `docker rm -f <name>`; spawn `docker run -i --rm --name <name> -v <pi-home>:/home/node/.pi -v <workspace>:/workspace <image>` as the ACP child |
//! | `import_history` | write `<pi-home>/agent/sessions/evy/<session_id>.jsonl` (temp + rename, see `pi_session`). Always a new file: Pi's `session/close` does not wait for its child, so an open session's file is never rewritten |
//! | `discard_session` | `session/close`, then delete the old file |
//! | `stop` | wait for the child to exit after stdin closes (≤ 5 s), then `docker rm -f` |
//!
//! Facts: `NPM_CONFIG_OFFLINE=true` is baked into the image; `defaultTools: []` and the disabled
//! extensions remove all tools; `samplingParams.reasoning_effort: "none"` turns thinking off.
//! Capabilities: `loadSession`, `sessionCapabilities: {list, close, delete}`, no `session/resume`.
//! Stop: `session/cancel` and wait for `stopReason: "cancelled"` before closing stdin.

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

pub const IMAGE_TAG: &str = "evy-runtime-pi:1.8.0-69377cb5";
pub const PI_VERSION: &str = "1.8.0";
pub const PI_ACP_COMMIT: &str = "69377cb5";
/// Container path of the session cwd and workspace mount.
pub const WORKSPACE: &str = "/workspace";

pub const DOCKERFILE: &str = include_str!("../../../../runtimes/pi/Dockerfile");
pub const MODELS_JSON: &str = include_str!("../../../../runtimes/pi/models.json");
pub const SETTINGS_JSON: &str = include_str!("../../../../runtimes/pi/settings.json");
pub const SYSTEM_MD: &str = include_str!("../../../../runtimes/pi/SYSTEM.md");

pub struct PiAdapter {
    layout: DataLayout,
    container: String,
}

impl PiAdapter {
    /// `host_id` names the container (`evy-<first 8 chars>-pi`). Never fails: Docker is located
    /// lazily, so a missing Docker shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig, host_id: &str) -> Self {
        PiAdapter {
            layout: config.layout(),
            container: container_name(host_id, RuntimeKind::Pi),
        }
    }
}

#[async_trait]
impl RuntimeAdapter for PiAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Pi
    }

    fn describe(&self) -> RuntimeDescription {
        RuntimeDescription {
            kind: RuntimeKind::Pi,
            image: IMAGE_TAG.to_string(),
            container: self.container.clone(),
            session_cwd: WORKSPACE.to_string(),
            versions: BTreeMap::from([
                ("pi".to_string(), PI_VERSION.to_string()),
                ("pi-acp".to_string(), PI_ACP_COMMIT.to_string()),
            ]),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        todo!("Task 8")
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        todo!("Task 8")
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        todo!("Task 8")
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        todo!("Task 8")
    }

    async fn stop(&self) -> Result<()> {
        todo!("Task 8")
    }

    async fn cleanup(&self) -> Result<()> {
        todo!("Task 8")
    }
}
