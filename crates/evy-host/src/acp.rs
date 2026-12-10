//! ACP v1 client over stdio (owner: Task 2; Task 7 may swap the internals).
//!
//! Reference: `$S/acp-iroh-spike/acp_client/src/main.rs` and `examples/tolerance.rs`. Facts from the
//! spikes (plan section 2):
//! - `agent-client-protocol = "=5.8.0"` works under plain tokio; types are under
//!   `agent_client_protocol::v1::schema::*`; use `agent_client_protocol::v1::Responder`.
//! - Route **every** notification through one `UntypedMessage` handler and parse `session/update`
//!   leniently: a typed handler silently drops updates with unknown variants.
//! - Handlers block the dispatch loop: move responders out through a channel.
//! - The child's stderr goes to the [`LogSink`] line by line (never parsed).
//!
//! Ordering contract, enforced inside the connection's single reader task (the only place that
//! sees wire order):
//! - At most one operation (`load` or `prompt`) is in flight per connection; the engine never
//!   overlaps them.
//! - Every `session/update` that arrives while a `session/load` is in flight is **replay** and is
//!   dropped (logged at debug level).
//! - Updates that arrive while a prompt is in flight go to that prompt's stream; its `Done` is
//!   pushed after the last update that preceded the response on the wire.
//! - Updates outside any operation, unknown update variants, and `session/request_permission`
//!   (answered `Cancelled`) go to the log sink only.

#![allow(unused_variables)] // stub: remove when implemented

use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::api::LogSink;

use agent_client_protocol as _; // stub: remove when implemented

/// Timeout for `initialize` inside [`AcpConnection::spawn`].
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the agent reported in `initialize`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `agentInfo.name` (empty if the agent sent none).
    pub name: String,
    /// `agentInfo.version` (empty if the agent sent none).
    pub version: String,
    pub protocol_version: u32,
    /// `agentCapabilities` as sent on the wire (e.g. `loadSession`, `sessionCapabilities`).
    pub capabilities: serde_json::Value,
}

/// One ordered stream per prompt. `Done` is always last; nothing follows it, and the stream always
/// ends with exactly one `Done` (also when the connection dies).
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    /// `agent_message_chunk` text.
    MessageChunk(String),
    /// `agent_thought_chunk` text.
    ThoughtChunk(String),
    /// `usage_update` (`used` / `size` tokens of the context window).
    Usage {
        used: u64,
        size: u64,
    },
    Done(TurnOutcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    /// `stopReason: "end_turn"`. Only these turns become records.
    EndTurn,
    /// `stopReason: "cancelled"`.
    Cancelled,
    /// JSON-RPC error, unknown/other stop reason, or connection closed.
    Failed(String),
}

/// A live ACP connection to one agent child process. `Send + Sync`; methods take `&self` so the
/// engine can share it (e.g. in an `Arc`) between its loop and spawned tasks.
pub struct AcpConnection {
    // stub: request channel to the connection task, child handle, connection id.
    _private: (),
}

impl AcpConnection {
    /// Spawn `cmd` (stdin/stdout piped, stderr → `log`, `kill_on_drop`), run `initialize`
    /// (protocol v1, [`INITIALIZE_TIMEOUT`]) and return the connection plus what the agent reported.
    /// Fails if the child cannot start, exits, or `initialize` fails or times out.
    pub async fn spawn(
        cmd: tokio::process::Command,
        log: LogSink,
    ) -> Result<(AcpConnection, AgentInfo)> {
        todo!("Task 2")
    }

    /// Unique per connection within the process; tags exit notices so the engine can tell a
    /// planned stop of an old connection from a crash of the current one.
    pub fn id(&self) -> u64 {
        todo!("Task 2")
    }

    /// `session/new` with `cwd`; returns the new session id.
    pub async fn new_session(&self, cwd: &str) -> Result<String> {
        todo!("Task 2")
    }

    /// `session/load`. Every `session/update` received before the response is replay and is
    /// dropped. Returns once the agent answered.
    pub async fn load_session(&self, session_id: &str, cwd: &str) -> Result<()> {
        todo!("Task 2")
    }

    /// `session/list`; returns the session ids.
    pub async fn list_sessions(&self) -> Result<Vec<String>> {
        todo!("Task 2")
    }

    /// `session/close`. A no-op (`Ok`) if the agent lacks the capability.
    pub async fn close_session(&self, session_id: &str) -> Result<()> {
        todo!("Task 2")
    }

    /// Send `session/prompt` with one text block and return its ordered event stream. Never blocks;
    /// errors arrive as `Done(Failed(..))`.
    pub fn prompt(&self, session_id: &str, text: &str) -> mpsc::UnboundedReceiver<TurnEvent> {
        todo!("Task 2")
    }

    /// Send the `session/cancel` notification. The prompt's stream then ends with
    /// `Done(Cancelled)` (or whatever the agent answers).
    pub fn cancel(&self, session_id: &str) {
        todo!("Task 2")
    }

    /// Resolves with a human-readable reason when the child exits or the transport closes.
    /// Cancel-safe and callable any number of times (the engine `select!`s on it in a loop);
    /// resolves immediately once closed.
    pub async fn closed(&self) -> String {
        todo!("Task 2")
    }

    /// Close stdin, wait up to `grace` for the child to exit, then kill it. Any in-flight prompt
    /// stream ends with `Done(Failed(..))`.
    pub async fn shutdown(self, grace: Duration) {
        todo!("Task 2")
    }
}
