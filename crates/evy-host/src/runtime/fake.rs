//! Fake adapter for tests (owner: Task 10): spawns `evy-fake-agent` as the ACP child.
//!
//! # Import file format (shared with `src/bin/evy-fake-agent.rs`, Task 2)
//!
//! A session lives in `<state-dir>/<session_id>.json`:
//!
//! ```json
//! {"messages": [{"role": "user", "text": "my code is ZX-4471"},
//!               {"role": "assistant", "text": "Noted."}]}
//! ```
//!
//! `role` is `"user"` or `"assistant"`; messages alternate in canonical order. The fake agent
//! persists its own sessions in the same format (so `session/load` works across restarts) and
//! `session/load` of any id whose file exists in the state dir works, which is how
//! [`RuntimeAdapter::import_history`] imports: write the file (temp + rename), nothing else.
//!
//! The agent is started as `<agent_bin> --state-dir <state_dir> --name <fake-pi|fake-hermes>`.
//! Fault-injection knobs (failing `prepare`/`start`/`import_history`, crash on load, …) are added
//! here as the engine tests need them.

#![allow(unused_variables, dead_code)] // stub: remove when implemented

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use crate::acp::AcpConnection;
use crate::api::LogSink;
use crate::runtime::{
    HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeDescription, RuntimeKind, StartedRuntime,
};

pub struct FakeAdapter {
    kind: RuntimeKind,
    state_dir: PathBuf,
    agent_bin: PathBuf,
}

impl FakeAdapter {
    /// `agent_bin` is the `evy-fake-agent` binary; integration tests pass
    /// `env!("CARGO_BIN_EXE_evy-fake-agent")` (that variable only exists in integration tests,
    /// so the library cannot find the binary on its own).
    pub fn new(
        kind: RuntimeKind,
        state_dir: impl Into<PathBuf>,
        agent_bin: impl Into<PathBuf>,
    ) -> Self {
        FakeAdapter {
            kind,
            state_dir: state_dir.into(),
            agent_bin: agent_bin.into(),
        }
    }
}

#[async_trait]
impl RuntimeAdapter for FakeAdapter {
    fn kind(&self) -> RuntimeKind {
        self.kind
    }

    fn describe(&self) -> RuntimeDescription {
        todo!("Task 10")
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        todo!("Task 10")
    }

    async fn start(&self, log: LogSink) -> Result<StartedRuntime> {
        todo!("Task 10")
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        todo!("Task 10")
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        todo!("Task 10")
    }

    async fn stop(&self) -> Result<()> {
        todo!("Task 10")
    }

    async fn cleanup(&self) -> Result<()> {
        todo!("Task 10")
    }
}
