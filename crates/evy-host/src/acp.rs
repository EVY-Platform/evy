//! ACP v1 client over stdio.
//!
//! # Design
//!
//! A hand-rolled newline-delimited JSON-RPC 2.0 client over the child's stdio. Outgoing messages
//! are built from the `agent-client-protocol` v1 schema types (so their shape is the spec's), but
//! the transport and dispatch are ours, because the ordering contract below needs one task that
//! sees every incoming line in wire order and acts on it before reading the next:
//!
//! - In `agent-client-protocol` 5.8, a response is handed to the awaiting task through a oneshot,
//!   so an update that arrives right after a prompt's response could be pushed into the prompt's
//!   stream before that task pushes `Done`, or a replay update could be judged after the load
//!   state was cleared. Here the reader task pushes `Done` itself.
//! - The crate answers a non-JSON stdout line with a JSON-RPC error written to the agent's stdin.
//!   Here such a line is logged and skipped.
//! - Typed prompt results reject unknown stop reasons and typed update handlers drop unknown
//!   variants; here both are read leniently.
//!
//! Tasks: a **writer** owns the child's stdin; a **line reader** owns stdout and forwards raw
//! lines; the **dispatcher** (the only place that sees wire order) owns the protocol state
//! transitions; a **waiter** owns the [`tokio::process::Child`] and kills it on request or when
//! the connection is dropped; a stderr task forwards the child's stderr to the [`LogSink`] line by
//! line (never parsed).
//!
//! # Ordering contract
//!
//! Enforced inside the dispatcher task:
//! - At most one operation (`load` or `prompt`) is in flight per connection; the engine never
//!   overlaps them.
//! - Every `session/update` that arrives while a `session/load` is in flight is **replay** and is
//!   dropped; one debug line per load reports how many were dropped.
//! - Updates that arrive while a prompt is in flight go to that prompt's stream; its `Done` is
//!   pushed after the last update that preceded the response on the wire.
//! - Updates outside any operation, unknown update variants, and `session/request_permission`
//!   (answered `Cancelled`) go to the log sink only.
//!
//! # Tolerance
//!
//! Extra fields anywhere (Hermes adds `usage` to prompt results), numeric or string request ids
//! from the agent, non-JSON stdout lines (logged, skipped), unknown stop reasons
//! (`Done(Failed)`), unknown notifications and update variants (logged). Our own request ids are
//! numbers; a response whose id is the same number as a string is accepted too.

use std::collections::HashMap;
use std::fmt;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, Implementation,
    InitializeRequest, ListSessionsRequest, LoadSessionRequest, NewSessionRequest, PromptRequest,
    RequestPermissionOutcome, RequestPermissionResponse, SessionNotification, TextContent,
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot, watch};

use crate::api::{LogSink, ToolActivity};
use crate::config::AcpSettings;
use crate::contracts::{ACP, RPC};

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
    ToolActivity(ToolActivity),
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
///
/// Dropping it kills the child.
pub struct AcpConnection {
    id: u64,
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Outgoing>,
    closed_rx: watch::Receiver<Option<String>>,
    /// Sending (or dropping) it makes the waiter task kill the child.
    kill: Mutex<Option<oneshot::Sender<()>>>,
    capabilities: Value,
    log: LogSink,
}

/// Connections opened so far in this process; ids count from `first_connection_id` (acp.json).
static CONNECTIONS_OPENED: LazyLock<AtomicU64> = LazyLock::new(AtomicU64::default);

/// State shared between the public API (which registers requests) and the dispatcher (which
/// completes them). Never locked across an `.await`.
struct Shared {
    state: Mutex<State>,
    settings: AcpSettings,
}

#[derive(Default)]
struct State {
    next_request_id: u64,
    pending: HashMap<u64, Pending>,
    /// Replayed updates dropped since the last `session/load` summary.
    replay_dropped: u64,
    /// Set once by the dispatcher when the connection is finished.
    closed: Option<String>,
}

enum Pending {
    /// Any request whose result goes back to an awaiting caller.
    Call {
        method: &'static str,
        tx: oneshot::Sender<std::result::Result<Value, RpcError>>,
    },
    /// `session/load`: while one is pending, every `session/update` is replay.
    Load {
        tx: oneshot::Sender<std::result::Result<Value, RpcError>>,
    },
    /// `session/prompt`: updates for `session_id` go to `tx`, then `Done`.
    Prompt {
        session_id: String,
        tx: mpsc::UnboundedSender<TurnEvent>,
    },
}

#[derive(Debug, Clone)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)?;
        if let Some(data) = &self.data {
            write!(f, ": {data}")?;
        }
        Ok(())
    }
}

enum Outgoing {
    Line(String),
    CloseStdin,
}

impl AcpConnection {
    /// Spawn `cmd` (stdin/stdout piped, stderr → `log`, `kill_on_drop`), run `initialize`
    /// (protocol v1, bounded by [`AcpSettings::initialize_timeout`]) and return the connection
    /// plus what the agent reported. Fails if the child cannot start, exits, or `initialize`
    /// fails or times out.
    pub async fn spawn(
        mut cmd: tokio::process::Command,
        log: LogSink,
        settings: &AcpSettings,
    ) -> Result<(AcpConnection, AgentInfo)> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let program = cmd.as_std().get_program().to_string_lossy().into_owned();
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to start agent {program}"))?;
        let stdin = child.stdin.take().context("child stdin missing")?;
        let stdout = child.stdout.take().context("child stdout missing")?;
        let stderr = child.stderr.take().context("child stderr missing")?;

        let id = ACP.first_connection_id + CONNECTIONS_OPENED.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                next_request_id: 1,
                ..State::default()
            }),
            settings: settings.clone(),
        });
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel();
        let (exit_tx, exit_rx) = oneshot::channel();
        let (line_tx, line_rx) = mpsc::unbounded_channel();

        let source = settings.log_source.clone();
        tokio::spawn(write_loop(stdin, out_rx, log.clone(), source.clone()));
        tokio::spawn(read_lines(stdout, line_tx, log.clone(), source));
        tokio::spawn(forward_stderr(
            stderr,
            log.clone(),
            settings.agent_log_source.clone(),
        ));
        tokio::spawn(wait_child(child, kill_rx, exit_tx));
        tokio::spawn(
            Dispatcher {
                shared: shared.clone(),
                out: out_tx.clone(),
                log: log.clone(),
                conn_id: id,
            }
            .run(line_rx, exit_rx, closed_tx),
        );

        let mut conn = AcpConnection {
            id,
            shared,
            out: out_tx,
            closed_rx,
            kill: Mutex::new(Some(kill_tx)),
            capabilities: Value::Null,
            log,
        };

        let request = initialize_request();
        let result = match tokio::time::timeout(
            settings.initialize_timeout,
            conn.call(&ACP.methods.initialize, to_params(&request)?),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => bail!(
                "agent {program} did not answer initialize within {:?}",
                settings.initialize_timeout
            ),
        };
        let info = parse_initialize(&result)?;
        if info.protocol_version != u32::from(ACP.protocol_version) {
            bail!(
                "agent {program} speaks ACP protocol version {}, EVY needs {}",
                info.protocol_version,
                ACP.protocol_version
            );
        }
        conn.capabilities = info.capabilities.clone();
        conn.log.info(
            &settings.log_source,
            format!(
                "connection {id}: initialized {} {} (protocol {})",
                info.name, info.version, info.protocol_version
            ),
        );
        Ok((conn, info))
    }

    /// Unique per connection within the process; tags exit notices so the engine can tell a
    /// planned stop of an old connection from a crash of the current one.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// `session/new` with `cwd`; returns the new session id.
    pub async fn new_session(&self, cwd: &str) -> Result<String> {
        let result = self
            .call(
                &ACP.methods.session_new,
                to_params(&NewSessionRequest::new(cwd).mcp_servers(Vec::new()))?,
            )
            .await?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("session/new result has no sessionId: {result}"))
    }

    /// `session/load`. Every `session/update` received before the response is replay and is
    /// dropped. Returns once the agent answered.
    pub async fn load_session(&self, session_id: &str, cwd: &str) -> Result<()> {
        let params = to_params(
            &LoadSessionRequest::new(session_id.to_owned(), cwd).mcp_servers(Vec::new()),
        )?;
        let (tx, rx) = oneshot::channel();
        self.send_request(&ACP.methods.session_load, params, Pending::Load { tx })?;
        finish_call(&ACP.methods.session_load, rx.await, &self.shared)?;
        Ok(())
    }

    /// `session/list`; returns the session ids (all pages).
    pub async fn list_sessions(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..self.shared.settings.list_pages {
            let request = ListSessionsRequest::new().cursor(cursor.clone());
            let result = self
                .call(&ACP.methods.session_list, to_params(&request)?)
                .await?;
            let sessions = result
                .get("sessions")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("session/list result has no sessions: {result}"))?;
            ids.extend(
                sessions
                    .iter()
                    .filter_map(|s| s.get("sessionId").and_then(Value::as_str))
                    .map(str::to_owned),
            );
            let next = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if next.is_none() || next == cursor {
                return Ok(ids);
            }
            cursor = next;
        }
        bail!("session/list kept returning more pages")
    }

    /// `session/close`. A no-op (`Ok`) if the agent lacks the capability.
    pub async fn close_session(&self, session_id: &str) -> Result<()> {
        let supported = self
            .capabilities
            .get("sessionCapabilities")
            .and_then(|c| c.get("close"))
            .is_some_and(|c| !c.is_null());
        if !supported {
            self.log.debug(
                &self.shared.settings.log_source,
                format!("session/close skipped for {session_id}: agent lacks the capability"),
            );
            return Ok(());
        }
        self.call(
            &ACP.methods.session_close,
            to_params(&CloseSessionRequest::new(session_id.to_owned()))?,
        )
        .await?;
        Ok(())
    }

    /// Send `session/prompt` with one text block and return its ordered event stream. Never blocks;
    /// errors arrive as `Done(Failed(..))`.
    pub fn prompt(&self, session_id: &str, text: &str) -> mpsc::UnboundedReceiver<TurnEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let request = PromptRequest::new(
            session_id.to_owned(),
            vec![ContentBlock::Text(TextContent::new(text))],
        );
        let params = match to_params(&request) {
            Ok(p) => p,
            Err(e) => {
                let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!("{e:#}"))));
                return rx;
            }
        };
        let pending = Pending::Prompt {
            session_id: session_id.to_owned(),
            tx: tx.clone(),
        };
        if let Err(e) = self.send_request(&ACP.methods.session_prompt, params, pending) {
            let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!("{e:#}"))));
        }
        rx
    }

    /// Send the `session/cancel` notification. The prompt's stream then ends with
    /// `Done(Cancelled)` (or whatever the agent answers).
    pub fn cancel(&self, session_id: &str) {
        match to_params(&CancelNotification::new(session_id.to_owned())) {
            Ok(params) => self.send_line(json!({
                "jsonrpc": RPC.jsonrpc,
                "method": ACP.methods.session_cancel,
                "params": params,
            })),
            Err(e) => self.log.error(
                &self.shared.settings.log_source,
                format!("session/cancel: {e:#}"),
            ),
        }
    }

    /// Resolves with a human-readable reason when the child exits or the transport closes.
    /// Cancel-safe and callable any number of times (the engine `select!`s on it in a loop);
    /// resolves immediately once closed.
    pub async fn closed(&self) -> String {
        let mut rx = self.closed_rx.clone();
        match rx.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            // The dispatcher always publishes a reason before it ends; this is a fallback.
            Err(_) => "connection task ended".to_owned(),
        }
    }

    /// Close stdin, wait up to `grace` for the child to exit, then kill it. Any in-flight prompt
    /// stream ends with `Done(Failed(..))`.
    pub async fn shutdown(self, grace: Duration) {
        let _ = self.out.send(Outgoing::CloseStdin);
        match tokio::time::timeout(grace, self.closed()).await {
            Ok(reason) => self.log.info(
                &self.shared.settings.log_source,
                format!("connection {}: stopped ({reason})", self.id),
            ),
            Err(_) => {
                self.log.warn(
                    &self.shared.settings.log_source,
                    format!(
                        "connection {}: agent still running {}ms after stdin closed; killing it",
                        self.id,
                        grace.as_millis()
                    ),
                );
                self.kill_child();
                if tokio::time::timeout(self.shared.settings.kill_wait, self.closed())
                    .await
                    .is_err()
                {
                    self.log.error(
                        &self.shared.settings.log_source,
                        format!("connection {}: agent did not exit after kill", self.id),
                    );
                }
            }
        }
    }

    fn kill_child(&self) {
        if let Some(kill) = self.kill.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = kill.send(());
        }
    }

    /// Registers `pending` under a fresh id, then queues the request (registration first, so the
    /// response can never arrive before the dispatcher knows the id).
    fn send_request(&self, method: &str, params: Value, pending: Pending) -> Result<()> {
        let id = {
            let mut state = self.shared.lock();
            if let Some(reason) = &state.closed {
                bail!("{method}: connection closed: {reason}");
            }
            let id = state.next_request_id;
            state.next_request_id += 1;
            state.pending.insert(id, pending);
            id
        };
        self.send_line(
            json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": method, "params": params}),
        );
        Ok(())
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.send_request(method, params, Pending::Call { method, tx })?;
        finish_call(method, rx.await, &self.shared)
    }

    fn send_line(&self, message: Value) {
        // Fails only after stdin was closed; the dispatcher then fails whatever is pending.
        let _ = self.out.send(Outgoing::Line(message.to_string()));
    }
}

impl Drop for AcpConnection {
    fn drop(&mut self) {
        self.kill_child();
    }
}

impl fmt::Debug for AcpConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpConnection")
            .field("id", &self.id)
            .field("closed", &*self.closed_rx.borrow())
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn finish_call(
    method: &str,
    received: std::result::Result<std::result::Result<Value, RpcError>, oneshot::error::RecvError>,
    shared: &Shared,
) -> Result<Value> {
    match received {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(anyhow!("{method} failed: {e}")),
        Err(_) => {
            let reason = shared.lock().closed.clone().unwrap_or_default();
            Err(anyhow!("{method}: connection closed: {reason}"))
        }
    }
}

fn to_params<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).context("failed to encode ACP request")
}

fn parse_initialize(result: &Value) -> Result<AgentInfo> {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("initialize result has no protocolVersion: {result}"))?;
    let agent_info = result.get("agentInfo");
    let field = |name: &str| {
        agent_info
            .and_then(|i| i.get(name))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(AgentInfo {
        name: field("name"),
        version: field("version"),
        protocol_version: u32::try_from(protocol_version).unwrap_or(u32::MAX),
        capabilities: result
            .get("agentCapabilities")
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

// ---------------------------------------------------------------------------------------------
// I/O tasks
// ---------------------------------------------------------------------------------------------

async fn write_loop(
    mut stdin: ChildStdin,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    log: LogSink,
    source: String,
) {
    while let Some(message) = rx.recv().await {
        match message {
            Outgoing::Line(mut line) => {
                line.push('\n');
                let written = async {
                    stdin.write_all(line.as_bytes()).await?;
                    stdin.flush().await
                }
                .await;
                if let Err(e) = written {
                    log.warn(&source, format!("writing to the agent failed: {e}"));
                    return;
                }
            }
            Outgoing::CloseStdin => return,
        }
    }
}

/// Forwards stdout line by line (lossy UTF-8). The channel closes at EOF.
async fn read_lines(
    stdout: tokio::process::ChildStdout,
    tx: mpsc::UnboundedSender<String>,
    log: LogSink,
    source: String,
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => return,
            Ok(_) => {
                if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                    return;
                }
            }
            Err(e) => {
                log.warn(&source, format!("reading from the agent failed: {e}"));
                return;
            }
        }
    }
}

async fn forward_stderr(stderr: tokio::process::ChildStderr, log: LogSink, source: String) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.trim().is_empty() {
            log.info(&source, line);
        }
    }
}

/// Owns the child: reports its exit, or kills it when asked (or when the connection is dropped,
/// which drops `kill`).
async fn wait_child(mut child: Child, kill: oneshot::Receiver<()>, exit: oneshot::Sender<String>) {
    let status = tokio::select! {
        status = child.wait() => status,
        _ = kill => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    let reason = match status {
        Ok(status) => describe_exit(status),
        Err(e) => format!("waiting for the agent failed: {e}"),
    };
    let _ = exit.send(reason);
}

fn describe_exit(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("agent exited on signal {signal}");
        }
    }
    match status.code() {
        Some(code) => format!("agent exited with code {code}"),
        None => format!("agent exited ({status})"),
    }
}

// ---------------------------------------------------------------------------------------------
// Dispatcher: the only place that sees wire order
// ---------------------------------------------------------------------------------------------

struct Dispatcher {
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Outgoing>,
    log: LogSink,
    conn_id: u64,
}

impl Dispatcher {
    async fn run(
        self,
        mut lines: mpsc::UnboundedReceiver<String>,
        mut exit: oneshot::Receiver<String>,
        closed: watch::Sender<Option<String>>,
    ) {
        let mut exit_reason: Option<String> = None;
        let drain_deadline = tokio::time::sleep(Duration::MAX);
        tokio::pin!(drain_deadline);
        loop {
            tokio::select! {
                biased;
                line = lines.recv() => match line {
                    Some(line) => self.handle_line(&line),
                    None => break, // stdout EOF
                },
                reason = &mut exit, if exit_reason.is_none() => {
                    exit_reason = Some(reason.unwrap_or_else(|_| "agent process lost".to_owned()));
                    drain_deadline
                        .as_mut()
                        .reset(tokio::time::Instant::now() + self.shared.settings.drain_after_exit);
                }
                _ = &mut drain_deadline => break, // exited but stdout held open elsewhere
            }
        }
        let reason = match exit_reason {
            Some(reason) => reason,
            None => match tokio::time::timeout(self.shared.settings.drain_after_exit, exit).await {
                Ok(Ok(reason)) => reason,
                _ => "agent closed its output".to_owned(),
            },
        };
        self.finish(reason, &closed);
    }

    /// Fails everything pending and publishes the close reason. Runs once, last.
    fn finish(&self, reason: String, closed: &watch::Sender<Option<String>>) {
        let pending = {
            let mut state = self.shared.lock();
            state.closed = Some(reason.clone());
            std::mem::take(&mut state.pending)
        };
        for (_, p) in pending {
            match p {
                Pending::Call { tx, .. } | Pending::Load { tx } => {
                    // The caller reads the reason from `State::closed`.
                    drop(tx);
                }
                Pending::Prompt { tx, .. } => {
                    let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!(
                        "connection closed: {reason}"
                    ))));
                }
            }
        }
        self.log.info(
            &self.shared.settings.log_source,
            format!("connection {} closed: {reason}", self.conn_id),
        );
        closed.send_replace(Some(reason));
    }

    fn handle_line(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(Value::Object(map)) => Value::Object(map),
            _ => {
                self.log.warn(
                    &self.shared.settings.log_source,
                    format!(
                        "agent stdout line is not JSON-RPC, skipped: {}",
                        clip(line, self.shared.settings.clip_bytes)
                    ),
                );
                return;
            }
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null());
        match (method, id) {
            (Some(method), Some(id)) => self.handle_request(method, id.clone(), &message),
            (Some(method), None) => self.handle_notification(method, &message),
            (None, Some(id)) => self.handle_response(id, &message),
            (None, None) => self.log.warn(
                &self.shared.settings.log_source,
                format!(
                    "unrecognised message from the agent: {}",
                    clip(line, self.shared.settings.clip_bytes)
                ),
            ),
        }
    }

    fn handle_response(&self, id: &Value, message: &Value) {
        let key = match id {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        };
        let pending = key.and_then(|k| self.shared.lock().pending.remove(&k));
        let Some(pending) = pending else {
            self.log.warn(
                &self.shared.settings.log_source,
                format!("response for unknown request id {id}"),
            );
            return;
        };
        let result: std::result::Result<Value, RpcError> = match message.get("error") {
            Some(error) if !error.is_null() => Err(RpcError {
                code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_owned(),
                data: error.get("data").cloned().filter(|d| !d.is_null()),
            }),
            _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        match pending {
            Pending::Call { method, tx } => {
                if let Err(e) = &result {
                    self.log.warn(
                        &self.shared.settings.log_source,
                        format!("{method} failed: {e}"),
                    );
                }
                let _ = tx.send(result);
            }
            Pending::Load { tx } => {
                // Summarise the replay once the last pending load is done, before its caller runs.
                let dropped = {
                    let mut state = self.shared.lock();
                    let loading = state
                        .pending
                        .values()
                        .any(|p| matches!(p, Pending::Load { .. }));
                    if loading {
                        0
                    } else {
                        std::mem::take(&mut state.replay_dropped)
                    }
                };
                if dropped > 0 {
                    self.log.debug(
                        &self.shared.settings.log_source,
                        format!("dropped {dropped} replayed updates during session/load"),
                    );
                }
                let _ = tx.send(result);
            }
            Pending::Prompt { session_id, tx } => {
                let outcome = match result {
                    Ok(result) => prompt_outcome(&result),
                    Err(e) => TurnOutcome::Failed(format!("session/prompt failed: {e}")),
                };
                if let TurnOutcome::Failed(reason) = &outcome {
                    self.log.warn(
                        &self.shared.settings.log_source,
                        format!("prompt in {session_id} failed: {reason}"),
                    );
                }
                let _ = tx.send(TurnEvent::Done(outcome));
            }
        }
    }

    fn handle_request(&self, method: &str, id: Value, message: &Value) {
        let response = if method == ACP.methods.request_permission {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let session = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let tool = params
                .get("toolCall")
                .and_then(|t| t.get("title").or_else(|| t.get("toolCallId")))
                .map(|t| t.to_string())
                .unwrap_or_else(|| "?".to_owned());
            self.log.warn(
                &self.shared.settings.log_source,
                format!("session/request_permission in {session} for {tool} answered cancelled"),
            );
            let result = serde_json::to_value(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled,
            ))
            .unwrap_or_else(|_| json!({"outcome": {"outcome": "cancelled"}}));
            json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})
        } else {
            self.log.warn(
                &self.shared.settings.log_source,
                format!("agent called unsupported method {method}; answered method not found"),
            );
            json!({
                "jsonrpc": RPC.jsonrpc,
                "id": id,
                "error": {"code": RPC.codes.method_not_found, "message": format!("Method not found: {method}")},
            })
        };
        let _ = self.out.send(Outgoing::Line(response.to_string()));
    }

    fn handle_notification(&self, method: &str, message: &Value) {
        if method != ACP.methods.session_update {
            self.log.debug(
                &self.shared.settings.log_source,
                format!("notification {method} ignored"),
            );
            return;
        }
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = params
            .get("update")
            .and_then(|u| u.get("sessionUpdate"))
            .and_then(Value::as_str)
            .unwrap_or("<missing>");

        // Decide where it goes while holding the lock, so the decision and the push happen in
        // wire order relative to responses (which also go through this task).
        let mut state = self.shared.lock();
        if state
            .pending
            .values()
            .any(|p| matches!(p, Pending::Load { .. }))
        {
            state.replay_dropped += 1;
            return;
        }
        let stream = state.pending.values().find_map(|p| match p {
            Pending::Prompt { session_id: s, tx } if s == session_id => Some(tx),
            _ => None,
        });
        let event = self.classify(kind, &params);
        match (stream, event) {
            (Some(tx), Some(event)) => {
                let _ = tx.send(event);
            }
            (None, Some(_)) => self.log.debug(
                &self.shared.settings.log_source,
                format!("{kind} for {session_id} outside any operation, logged only"),
            ),
            (_, None) => {}
        }
    }

    /// Turns an update into a stream event, or logs it and returns `None`.
    fn classify(&self, kind: &str, params: &Value) -> Option<TurnEvent> {
        let update = &params["update"];
        let clip_bytes = self.shared.settings.clip_bytes;
        match kind {
            "tool_call" | "tool_call_update" => {
                let input = tool_payload(
                    update.get("rawInput"),
                    self.shared.settings.tool_payload_bytes,
                );
                let output = tool_payload(
                    update
                        .get("rawOutput")
                        .filter(|value| !value.is_null())
                        .or_else(|| update.get("content")),
                    self.shared.settings.tool_payload_bytes,
                );
                Some(TurnEvent::ToolActivity(ToolActivity {
                    id: update.get("toolCallId")?.as_str()?.to_owned(),
                    title: update
                        .get("title")
                        .and_then(Value::as_str)
                        .map(|t| clip(t, clip_bytes)),
                    status: update
                        .get("status")
                        .and_then(Value::as_str)
                        .map(|t| clip(t, clip_bytes)),
                    input,
                    output,
                }))
            }
            "agent_message_chunk" | "agent_thought_chunk" => {
                let content = &update["content"];
                let is_text = content
                    .get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|t| t == "text");
                match content.get("text").and_then(Value::as_str) {
                    Some(text) if is_text => Some(if kind == "agent_message_chunk" {
                        TurnEvent::MessageChunk(text.to_owned())
                    } else {
                        TurnEvent::ThoughtChunk(text.to_owned())
                    }),
                    _ => {
                        self.log.debug(
                            &self.shared.settings.log_source,
                            format!(
                                "non-text {kind} ignored: {}",
                                clip(&content.to_string(), self.shared.settings.clip_bytes)
                            ),
                        );
                        None
                    }
                }
            }
            "usage_update" => match (
                update.get("used").and_then(Value::as_u64),
                update.get("size").and_then(Value::as_u64),
            ) {
                (Some(used), Some(size)) => Some(TurnEvent::Usage { used, size }),
                _ => {
                    self.log.warn(
                        &self.shared.settings.log_source,
                        format!("malformed usage_update ignored: {update}"),
                    );
                    None
                }
            },
            _ => {
                // Known variants we do not stream (plans, user chunks, …) are
                // routine; anything the v1 schema does not know is worth a warning.
                if serde_json::from_value::<SessionNotification>(params.clone()).is_ok() {
                    self.log.debug(
                        &self.shared.settings.log_source,
                        format!("{kind} update ignored"),
                    );
                } else {
                    self.log.warn(
                        &self.shared.settings.log_source,
                        format!(
                            "unknown session/update variant {kind:?} ignored: {}",
                            clip(&update.to_string(), self.shared.settings.clip_bytes)
                        ),
                    );
                }
                None
            }
        }
    }
}

fn prompt_outcome(result: &Value) -> TurnOutcome {
    match result.get("stopReason").and_then(Value::as_str) {
        Some("end_turn") => TurnOutcome::EndTurn,
        Some("cancelled") => TurnOutcome::Cancelled,
        Some(other) => TurnOutcome::Failed(format!("agent stopped: {other}")),
        None => TurnOutcome::Failed(format!("prompt result has no stopReason: {result}")),
    }
}

fn tool_payload(value: Option<&Value>, max_bytes: usize) -> Option<Value> {
    let value = value.filter(|value| !value.is_null())?;
    Some(if value.to_string().len() <= max_bytes {
        value.clone()
    } else {
        Value::String("Tool payload exceeds the history size limit.".into())
    })
}

/// Shortens long wire text for display or logging.
fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// What EVY announces in `initialize` (`config/contracts/acp.json`).
fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::from(ACP.protocol_version))
        .client_capabilities(ClientCapabilities::default())
        .client_info(Implementation::new(&ACP.client_name, crate::APP_VERSION))
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `unit` in `config/fixtures/host/acp.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        stop_reasons: Vec<StopReasonCase>,
        initialize: InitializeCases,
        wire: WireCases,
        clip: ClipCase,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StopReasonCase {
        response: Value,
        /// `end_turn`, `cancelled` or `failed`.
        outcome: String,
        /// Text a failure reason must mention.
        mentions: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct InitializeCases {
        full: Value,
        name: String,
        version: String,
        bare: Value,
        invalid: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WireCases {
        new_session: NewSessionCase,
        prompt: PromptCase,
        permission_cancelled: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NewSessionCase {
        cwd: String,
        expect: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PromptCase {
        session_id: String,
        text: String,
        expect: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ClipCase {
        /// A two-byte character, repeated so that `limit` falls inside one.
        char: String,
        repeat: usize,
        limit: usize,
        kept_chars: usize,
        short: String,
    }

    /// The file also holds the `tests/acp.rs` data under `connection`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        unit: Fixture,
        #[allow(dead_code)]
        connection: serde::de::IgnoredAny,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str::<File>(include_str!("../../../config/fixtures/host/acp.json"))
            .unwrap()
            .unit
    });

    #[test]
    fn stop_reasons() {
        for case in &FX.stop_reasons {
            let outcome = prompt_outcome(&case.response);
            match (case.outcome.as_str(), &outcome) {
                ("end_turn", TurnOutcome::EndTurn) | ("cancelled", TurnOutcome::Cancelled) => {}
                ("failed", TurnOutcome::Failed(reason)) => {
                    if let Some(mentions) = &case.mentions {
                        assert!(reason.contains(mentions.as_str()), "{reason}");
                    }
                }
                (want, got) => panic!("{}: want {want}, got {got:?}", case.response),
            }
        }
    }

    #[test]
    fn initialize_parsing_is_lenient() {
        let cases = &FX.initialize;
        let info = parse_initialize(&cases.full).unwrap();
        assert_eq!(info.name, cases.name);
        assert_eq!(info.version, cases.version);
        assert_eq!(info.capabilities["loadSession"], true);

        let bare = parse_initialize(&cases.bare).unwrap();
        assert_eq!(bare.name, "");
        assert_eq!(bare.capabilities, json!({}));
        assert!(parse_initialize(&cases.invalid).is_err());
    }

    #[test]
    fn requests_match_the_v1_wire_shape() {
        let wire = &FX.wire;
        let new = &wire.new_session;
        let p =
            to_params(&NewSessionRequest::new(new.cwd.as_str()).mcp_servers(Vec::new())).unwrap();
        assert_eq!(p, new.expect);
        let prompt = &wire.prompt;
        let p = to_params(&PromptRequest::new(
            prompt.session_id.as_str(),
            vec![ContentBlock::Text(TextContent::new(prompt.text.as_str()))],
        ))
        .unwrap();
        assert_eq!(p, prompt.expect);
        let p = to_params(&RequestPermissionResponse::new(
            RequestPermissionOutcome::Cancelled,
        ))
        .unwrap();
        assert_eq!(p, wire.permission_cancelled);
    }

    #[test]
    fn clip_respects_char_boundaries() {
        let case = &FX.clip;
        let s = case.char.repeat(case.repeat);
        // The limit falls inside a two-byte character: the cut moves back one byte.
        let c = clip(&s, case.limit);
        assert!(c.ends_with('…'));
        assert_eq!(c.chars().count(), case.kept_chars);
        assert_eq!(clip(&case.short, case.limit), case.short);
    }

    /// The ACP and JSON-RPC values the host used at the starting revision
    /// (`config/fixtures/host/compat/rpc.json`).
    #[test]
    fn protocol_values_match_the_recorded_ones() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../config/fixtures/host/compat/rpc.json"
        ))
        .unwrap();
        let codes = &golden["error_codes"];
        let c = &RPC.codes;
        for (name, code) in [
            ("parse_error", c.parse_error),
            ("invalid_request", c.invalid_request),
            ("method_not_found", c.method_not_found),
            ("invalid_params", c.invalid_params),
            ("internal_error", c.internal_error),
            ("resource_not_found", c.resource_not_found),
        ] {
            assert_eq!(code, codes[name], "{name}");
        }
        let acp = &golden["acp"];
        let mut params = to_params(&initialize_request()).unwrap();
        assert_eq!(params["clientInfo"]["version"], crate::APP_VERSION);
        params["clientInfo"]["version"] = acp["initialize_params"]["clientInfo"]["version"].clone();
        assert_eq!(params, acp["initialize_params"]);
        let m = &ACP.methods;
        assert_eq!(
            json!([
                m.initialize,
                m.session_new,
                m.session_load,
                m.session_list,
                m.session_close,
                m.session_prompt
            ]),
            acp["methods_host_sends"]["requests"]
        );
        assert_eq!(
            json!([m.session_cancel]),
            acp["methods_host_sends"]["notifications"]
        );
        assert_eq!(
            json!([m.request_permission]),
            acp["methods_host_handles"]["requests_from_agent"]
        );
        assert_eq!(
            json!([m.session_update]),
            acp["methods_host_handles"]["notifications_from_agent"]
        );
    }
}
