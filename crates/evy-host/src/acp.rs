//! ACP v1 client over stdio.
//!
//! # Design
//!
//! A hand-rolled newline-delimited JSON-RPC 2.0 client over the child's stdio. Outgoing messages
//! are built from the v1 types in `agent-client-protocol-schema`.
//!
//! The `agent-client-protocol` crate could keep the wire order too (`on_receiving_result`) and
//! hand over values its types do not know (`UntypedMessage`). EVY keeps its own client for the
//! lock the ordering contract below relies on: answering a permission request and ending its
//! prompt exclude each other because the client's own requests, the agent's waiting requests and
//! the order of outgoing lines all change under one lock. The crate keeps
//! its pending requests and its outgoing queue to itself.
//!
//! Tasks: a **writer** owns the child's stdin and reports a failed write, which closes the
//! connection even if the agent runs on; a **line reader** owns stdout and forwards raw
//! lines; the **dispatcher** (the only place that sees wire order) owns the protocol state
//! transitions; a **waiter** owns the [`tokio::process::Child`] and kills it on request or when
//! the connection is dropped; a stderr task forwards the child's stderr to the [`LogSink`] line by
//! line (never parsed). A prompt that asks for permission also gets a short-lived task that
//! notices its stream losing its reader, since nobody could answer the agent after that.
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
//! - Updates outside any operation and unknown update variants go to the log sink only.
//! - A `session/request_permission` for a live prompt goes to that prompt's stream as
//!   [`TurnEvent::PermissionRequested`] and waits for its one answer (see the `permission`
//!   module). Every stream event but `Done` is pushed with the state lock held. A prompt's
//!   requests are retired and its registration removed in one critical section, and `Done` is
//!   sent after it, so nothing follows `Done`.
//! - A `tool_call_update` for a tool call id that a question of the prompt named only mirrors
//!   the question and is dropped, unless a `tool_call` started that id. The start and every
//!   update after it arrive, whether or not the question still waits.
//! - A permission request outside a live prompt (no prompt in that session, one being
//!   cancelled, a `session/load` in flight, the connection closing) is answered `cancelled` at
//!   once and goes to the log sink only.
//!
//! # Tolerance
//!
//! Extra fields anywhere (Hermes adds `usage` to prompt results), numeric or string request ids
//! from the agent, non-JSON stdout lines (logged, skipped) and unknown stop reasons
//! (`Done(Failed)`). Our own request ids are numbers; a response whose id is the same number as a
//! string is accepted too.

mod permission;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock, Implementation,
    InitializeRequest, ListSessionsRequest, LoadSessionRequest, NewSessionRequest, PromptRequest,
    SessionNotification, TextContent,
};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::{AcpSettings, Component};
use crate::contracts::{ACP, APP_VERSION, RPC};
use crate::log::LogSink;
use crate::record::ToolActivity;
use crate::text::clip;

pub use permission::{
    NativeDiff, PermissionChoice, PermissionOptionKind, PermissionReply, PermissionRequest,
    RequestKey, ResolveError, ToolKind, WireId,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `agentInfo.name` (empty if the agent sent none).
    pub name: String,
    /// `agentInfo.version` (empty if the agent sent none).
    pub version: String,
    pub protocol_version: u32,
    /// `agentCapabilities` as sent on the wire (e.g. `loadSession`, `sessionCapabilities`).
    pub capabilities: Value,
}

/// One ordered stream per prompt. `Done` is always last; nothing follows it, and the stream always
/// ends with exactly one `Done` (also when the connection dies).
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    /// `agent_message_chunk` text.
    MessageChunk(String),
    /// `agent_thought_chunk` text.
    ThoughtChunk(String),
    /// `tool_call`: the runtime announces a call, which may already run.
    ToolStarted(ToolActivity),
    /// `tool_call_update`: progress or the end of a call.
    ToolActivity(ToolActivity),
    /// `usage_update` (`used` / `size` tokens of the context window).
    Usage {
        used: u64,
        size: u64,
    },
    /// The agent asks before a tool call and waits; answer with
    /// [`AcpConnection::resolve_permission`]. Seeing a tool's progress never means it may run.
    PermissionRequested(PermissionRequest),
    /// The request no longer waits and was not answered by a reply: its prompt ended or was
    /// cancelled, or the connection is going away. It was answered `cancelled`.
    PermissionWithdrawn(RequestKey),
    /// Another request would exceed what may wait. Pushed before those already waiting are
    /// withdrawn, so the engine stops the turn for too many questions.
    PermissionOverflow,
    Done(TurnOutcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    /// `stopReason: "end_turn"`. Only these turns become records.
    EndTurn,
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
    pid: Option<u32>,
    capabilities: Value,
    log: LogSink,
}

/// Connections opened so far in this process; ids count from `contracts::ACP.first_connection_id`.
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
    /// `shutdown` began: stdin is closing, so nothing more can be answered.
    closing: bool,
    /// The agent's permission requests that wait for a reply (apart from `pending`, which holds
    /// the client's own requests).
    inbound: permission::Inbound,
}

/// How [`AcpConnection::shutdown`] ended the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// It exited by itself once stdin closed.
    Exited,
    /// It outlived the grace and was killed.
    Killed,
}

enum Pending {
    Call {
        method: &'static str,
        tx: oneshot::Sender<std::result::Result<Value, RpcError>>,
    },
    /// `session/load`: while one is pending, every `session/update` is replay.
    Load {
        /// Answered with the number of replayed updates dropped.
        tx: oneshot::Sender<std::result::Result<u64, RpcError>>,
    },
    /// `session/prompt`: updates for `session_id` go to `tx`, then `Done`.
    Prompt {
        session_id: String,
        tx: mpsc::UnboundedSender<TurnEvent>,
        /// `session/cancel` was sent: permission requests are answered `cancelled` on arrival.
        cancelled: bool,
        cards: Cards,
        /// Dropped with the prompt, which ends the task watching for a dropped stream reader.
        watch: Option<oneshot::Sender<()>>,
    },
}

/// The tool call ids one prompt used, to tell an agent's card for its question from a tool.
#[derive(Default)]
struct Cards {
    /// Named by a permission request, however that was answered.
    asked: HashSet<String>,
    /// Announced by a `tool_call`: a real call, even when a question names it too.
    started: HashSet<String>,
}

impl Cards {
    /// Hermes closes the card of a question after its answer, under an id no tool call has.
    fn only_asked(&self, id: &str) -> bool {
        self.asked.contains(id) && !self.started.contains(id)
    }
}

impl State {
    /// A load is in flight: every update is replay and no prompt is eligible for permissions.
    fn loading(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p, Pending::Load { .. }))
    }

    /// The in-flight, uncancelled prompt of `session`, when the connection is not loading or
    /// closing. The sender is that prompt's ordered stream: registration and retirement both
    /// push on it while this state is locked.
    fn live_prompt(&self, session: &str) -> Option<(u64, mpsc::UnboundedSender<TurnEvent>)> {
        if self.loading() || self.closing {
            return None;
        }
        self.pending.iter().find_map(|(id, pending)| match pending {
            Pending::Prompt {
                session_id,
                tx,
                cancelled: false,
                ..
            } if session_id == session => Some((*id, tx.clone())),
            _ => None,
        })
    }

    /// Answers every waiting permission request of `prompt` with `cancelled` and tells the
    /// prompt's stream (while the prompt is still registered). Returns how many there were.
    fn retire(&mut self, prompt: u64, out: &mpsc::UnboundedSender<Outgoing>) -> usize {
        let retired = self.inbound.retire(prompt);
        let stream = match self.pending.get(&prompt) {
            Some(Pending::Prompt { tx, .. }) => Some(tx),
            _ => None,
        };
        for request in &retired {
            let answer = permission::cancelled(&request.key.wire_id().to_value());
            queue(out, answer.to_string());
            if let Some(tx) = stream {
                let _ = tx.send(TurnEvent::PermissionWithdrawn(request.key.clone()));
            }
        }
        retired.len()
    }

    fn retire_all(&mut self, out: &mpsc::UnboundedSender<Outgoing>) -> usize {
        let prompts = self.inbound.prompts();
        prompts.into_iter().map(|p| self.retire(p, out)).sum()
    }

    /// Sends `session/cancel` for `prompt` and retires its permission requests; requests that
    /// arrive for it afterwards are answered `cancelled` at once.
    fn cancel_prompt(&mut self, prompt: u64, out: &mpsc::UnboundedSender<Outgoing>) -> usize {
        let Some(Pending::Prompt {
            session_id,
            cancelled,
            ..
        }) = self.pending.get_mut(&prompt)
        else {
            return 0;
        };
        *cancelled = true;
        if let Ok(line) = cancel_line(session_id) {
            queue(out, line);
        }
        self.retire(prompt, out)
    }
}

fn cancel_line(session_id: &str) -> Result<String> {
    let params = to_params(&CancelNotification::new(session_id.to_owned()))?;
    Ok(json!({
        "jsonrpc": RPC.jsonrpc,
        "method": ACP.methods.session_cancel,
        "params": params,
    })
    .to_string())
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

/// The agent answered a request with an error.
#[derive(Debug)]
pub struct AgentError {
    method: String,
    error: RpcError,
}

impl AgentError {
    /// The agent failed inside, rather than refusing the request.
    pub fn is_internal(&self) -> bool {
        self.error.code == RPC.codes.internal_error
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.method, self.error)
    }
}

impl std::error::Error for AgentError {}

enum Outgoing {
    Line(String),
    CloseStdin,
}

/// Queues `line` for the agent. `false` once the writer ended, because `shutdown` closed stdin or
/// because a write failed. Callers may ignore that: in both cases the connection is closing, and
/// the dispatcher then fails whatever is pending ([`Dispatcher::finish`]).
fn queue(out: &mpsc::UnboundedSender<Outgoing>, line: String) -> bool {
    out.send(Outgoing::Line(line)).is_ok()
}

/// An agent process that runs and has not been asked anything yet. Dropping it kills the child.
pub(crate) struct LaunchedAgent {
    conn: AcpConnection,
    program: String,
}

impl LaunchedAgent {
    pub(crate) fn pid(&self) -> Option<u32> {
        self.conn.pid()
    }

    /// Runs `initialize` and checks the protocol version.
    pub(crate) async fn initialize(self) -> Result<(AcpConnection, AgentInfo)> {
        let LaunchedAgent { mut conn, program } = self;
        let timeout = conn.shared.settings.initialize_timeout;
        let request = initialize_request();
        let result = match tokio::time::timeout(
            timeout,
            conn.call(ACP.methods.initialize, to_params(&request)?),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => bail!("agent {program} did not answer initialize within {timeout:?}"),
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
            Component::Acp,
            format!(
                "connection {}: initialized {} {} (protocol {})",
                conn.id, info.name, info.version, info.protocol_version
            ),
        );
        Ok((conn, info))
    }
}

impl AcpConnection {
    /// Spawn `cmd` (stdin/stdout piped, stderr → `log`, `kill_on_drop`), run `initialize`
    /// (protocol v1, bounded by [`AcpSettings::initialize_timeout`]) and return the connection
    /// plus what the agent reported. Fails if the child cannot start, exits, or `initialize`
    /// fails or times out.
    pub async fn spawn(
        cmd: tokio::process::Command,
        log: LogSink,
        settings: &AcpSettings,
    ) -> Result<(AcpConnection, AgentInfo)> {
        AcpConnection::launch(cmd, log, settings)?
            .initialize()
            .await
    }

    /// The first half of [`AcpConnection::spawn`]: the child runs and has been asked nothing.
    pub(crate) fn launch(
        mut cmd: tokio::process::Command,
        log: LogSink,
        settings: &AcpSettings,
    ) -> Result<LaunchedAgent> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let program = cmd.as_std().get_program().to_string_lossy().into_owned();
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to start agent {program}"))?;
        let pid = child.id();
        let stdin = child.stdin.take().context("child stdin missing")?;
        let stdout = child.stdout.take().context("child stdout missing")?;
        let stderr = child.stderr.take().context("child stderr missing")?;

        let id = ACP.first_connection_id + CONNECTIONS_OPENED.fetch_add(1, Ordering::Relaxed);
        let shared = Shared::new(settings);
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel();
        let (exit_tx, exit_rx) = oneshot::channel();
        let (write_failed_tx, write_failed_rx) = oneshot::channel();
        let (line_tx, line_rx) = mpsc::unbounded_channel();

        tokio::spawn(write_loop(stdin, out_rx, write_failed_tx, log.clone()));
        tokio::spawn(read_lines(stdout, line_tx, log.clone()));
        tokio::spawn(forward_stderr(stderr, log.clone()));
        tokio::spawn(wait_child(child, kill_rx, exit_tx));
        tokio::spawn(
            Dispatcher {
                shared: shared.clone(),
                out: out_tx.clone(),
                log: log.clone(),
                conn_id: id,
            }
            .run(line_rx, exit_rx, write_failed_rx, closed_tx),
        );

        let conn = AcpConnection {
            id,
            shared,
            out: out_tx,
            closed_rx,
            kill: Mutex::new(Some(kill_tx)),
            pid,
            capabilities: Value::Null,
            log,
        };
        Ok(LaunchedAgent { conn, program })
    }

    /// Unique per connection within the process; tags exit notices so the engine can tell a
    /// planned stop of an old connection from a crash of the current one.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The agent process id (also its process group when the command was started in one).
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub async fn new_session(&self, cwd: &str) -> Result<String> {
        let result = self
            .call(
                ACP.methods.session_new,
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
    /// dropped. Permission requests still waiting are answered `cancelled` before the load is
    /// sent. Returns once the agent answered, with the number of replayed updates dropped.
    pub async fn load_session(&self, session_id: &str, cwd: &str) -> Result<u64> {
        let params = to_params(
            &LoadSessionRequest::new(session_id.to_owned(), cwd).mcp_servers(Vec::new()),
        )?;
        let (tx, rx) = oneshot::channel();
        self.send_request(ACP.methods.session_load, params, Pending::Load { tx })?;
        finish_call(ACP.methods.session_load, rx.await, &self.shared)
    }

    pub async fn list_sessions(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..self.shared.settings.limits.list_pages {
            let request = ListSessionsRequest::new().cursor(cursor.clone());
            let result = self
                .call(ACP.methods.session_list, to_params(&request)?)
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
                Component::Acp,
                format!("session/close skipped for {session_id}: agent lacks the capability"),
            );
            return Ok(());
        }
        self.call(
            ACP.methods.session_close,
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
            cancelled: false,
            cards: Cards::default(),
            watch: None,
        };
        if let Err(e) = self.send_request(ACP.methods.session_prompt, params, pending) {
            let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!("{e:#}"))));
        }
        rx
    }

    /// Send the `session/cancel` notification. The prompt's stream then ends with
    /// `Done(Cancelled)` (or whatever the agent answers). Permission requests waiting in that
    /// session are answered `cancelled` and withdrawn from the stream first, and any that still
    /// arrive for the prompt are answered `cancelled` at once.
    pub fn cancel(&self, session_id: &str) {
        let mut state = self.shared.lock();
        let prompts: Vec<u64> = state
            .pending
            .iter()
            .filter_map(|(id, p)| match p {
                Pending::Prompt { session_id: s, .. } if s == session_id => Some(*id),
                _ => None,
            })
            .collect();
        if prompts.is_empty() {
            drop(state);
            match cancel_line(session_id) {
                Ok(line) => {
                    queue(&self.out, line);
                }
                Err(e) => self
                    .log
                    .error(Component::Acp, format!("session/cancel: {e:#}")),
            }
            return;
        }
        let retired: usize = prompts
            .into_iter()
            .map(|prompt| state.cancel_prompt(prompt, &self.out))
            .sum();
        drop(state);
        if retired > 0 {
            self.log.info(
                Component::Acp,
                format!(
                    "session/cancel in {session_id}: {retired} permission request(s) answered cancelled"
                ),
            );
        }
    }

    /// Answer the permission request `key` names: once, with one of the options it offers or
    /// with the ACP `cancelled` outcome. Never blocks. Fails, sending nothing, if the request is
    /// not waiting any more (see [`ResolveError`]); a second call for one key always fails.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "public API: each reply is given once, so the caller hands it over"
    )]
    pub fn resolve_permission(
        &self,
        key: &RequestKey,
        reply: PermissionReply,
    ) -> std::result::Result<(), ResolveError> {
        let request = {
            let mut state = self.shared.lock();
            let State {
                inbound,
                pending,
                closed,
                closing,
                ..
            } = &mut *state;
            let open = closed.is_none() && !*closing;
            let (request, outcome) = inbound.resolve(self.id, key, &reply, |prompt| {
                open && matches!(
                    pending.get(&prompt),
                    Some(Pending::Prompt {
                        cancelled: false,
                        ..
                    })
                )
            })?;
            // Queued with the lock held: nothing else can answer this request in between.
            let answer = permission::response(&key.wire_id().to_value(), outcome);
            if !queue(&self.out, answer.to_string()) {
                return Err(ResolveError::PromptEnded);
            }
            request
        };
        self.log.info(
            Component::Acp,
            format!(
                "{} {} in {} ({}) answered {}",
                ACP.methods.request_permission,
                request.key,
                request.session_id,
                request.kind_label(),
                reply.label()
            ),
        );
        Ok(())
    }

    /// Resolves with a human-readable reason when the child exits, closes its output or can no
    /// longer be written to.
    /// Cancel-safe and callable any number of times (the engine `select!`s on it in a loop);
    /// resolves immediately once closed.
    pub async fn closed(&self) -> String {
        let mut rx = self.closed_rx.clone();
        match rx.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            // The dispatcher publishes a reason before it ends, so it died without one.
            Err(_) => "connection task ended".to_owned(),
        }
    }

    /// Close stdin, wait up to `grace` for the child to exit, then kill it. Any in-flight prompt
    /// stream ends with `Done(Failed(..))`; permission requests still waiting are answered
    /// `cancelled` first.
    ///
    /// This stops the agent whoever else still holds the connection, and every later request is
    /// refused.
    pub async fn shutdown(&self, grace: Duration) -> Stopped {
        {
            // Answer what still waits while the agent can read it.
            let mut state = self.shared.lock();
            state.closing = true;
            state.retire_all(&self.out);
        }
        let _ = self.out.send(Outgoing::CloseStdin);
        let stopped = if tokio::time::timeout(grace, self.closed()).await.is_err() {
            self.log.warn(
                Component::Acp,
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
                    Component::Acp,
                    format!("connection {}: agent did not exit after kill", self.id),
                );
            }
            Stopped::Killed
        } else {
            Stopped::Exited
        };
        // An agent can close its output and keep running: it does not outlive the stop.
        self.kill_child();
        stopped
    }

    fn kill_child(&self) {
        if let Some(kill) = self
            .kill
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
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
            if state.closing {
                bail!("{method}: connection closing");
            }
            if matches!(pending, Pending::Load { .. }) {
                // Whatever asked before the load belongs to a session state that is being
                // replaced; the answers are queued ahead of the load request.
                state.retire_all(&self.out);
            }
            let id = state.next_request_id;
            state.next_request_id += 1;
            state.pending.insert(id, pending);
            id
        };
        let mut request = json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": method});
        request["params"] = params;
        queue(&self.out, request.to_string());
        Ok(())
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.send_request(method, params, Pending::Call { method, tx })?;
        finish_call(method, rx.await, &self.shared)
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
    fn new(settings: &AcpSettings) -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::new(State {
                next_request_id: 1,
                ..State::default()
            }),
            settings: settings.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn finish_call<T>(
    method: &str,
    received: std::result::Result<std::result::Result<T, RpcError>, oneshot::error::RecvError>,
    shared: &Shared,
) -> Result<T> {
    match received {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(AgentError {
            method: method.to_owned(),
            error,
        }
        .into()),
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

/// Owns the child's stdin. A failed write ends it and is reported through `failed`, which is
/// dropped unused when stdin is closed on purpose.
async fn write_loop(
    mut stdin: ChildStdin,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    failed: oneshot::Sender<String>,
    log: LogSink,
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
                    let reason = format!("writing to the agent failed: {e}");
                    log.warn(Component::Acp, reason.clone());
                    let _ = failed.send(reason);
                    return;
                }
            }
            Outgoing::CloseStdin => return,
        }
    }
}

async fn read_lines(
    stdout: tokio::process::ChildStdout,
    tx: mpsc::UnboundedSender<String>,
    log: LogSink,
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
                log.warn(
                    Component::Acp,
                    format!("reading from the agent failed: {e}"),
                );
                return;
            }
        }
    }
}

async fn forward_stderr(stderr: tokio::process::ChildStderr, log: LogSink) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.trim().is_empty() {
            log.info(Component::Agent, line);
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

struct Dispatcher {
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Outgoing>,
    log: LogSink,
    conn_id: u64,
}

impl Dispatcher {
    /// Handles the agent's lines until its output ends. Once the agent exited or a write to it
    /// failed, its output is read for `drain_after_exit` more and then the connection closes. An
    /// exit names the reason over a failed write, which is often only its first symptom.
    async fn run(
        self,
        mut lines: mpsc::UnboundedReceiver<String>,
        mut exit: oneshot::Receiver<String>,
        mut write_failed: oneshot::Receiver<String>,
        closed: watch::Sender<Option<String>>,
    ) {
        let drain_end = || tokio::time::Instant::now() + self.shared.settings.drain_after_exit;
        let mut exit_reason: Option<String> = None;
        let mut write_error: Option<String> = None;
        let mut writing = true;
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
                    drain_deadline.as_mut().reset(drain_end());
                }
                error = &mut write_failed, if writing => {
                    writing = false;
                    write_error = error.ok();
                    if write_error.is_some() && exit_reason.is_none() {
                        drain_deadline.as_mut().reset(drain_end());
                    }
                }
                // Exited but stdout held open elsewhere, or alive but not reading its input.
                () = &mut drain_deadline => break,
            }
        }
        let reason = if let Some(reason) = exit_reason {
            reason
        } else {
            if write_error.is_none() {
                drain_deadline.as_mut().reset(drain_end());
            }
            tokio::select! {
                biased;
                Ok(reason) = &mut exit => reason,
                () = &mut drain_deadline => {
                    write_error.unwrap_or_else(|| "agent closed its output".to_owned())
                }
            }
        };
        self.finish(reason, &closed);
    }

    /// Fails everything pending and publishes the close reason. Runs once, last.
    fn finish(&self, reason: String, closed: &watch::Sender<Option<String>>) {
        let pending = {
            let mut state = self.shared.lock();
            state.closed = Some(reason.clone());
            // Withdrawn while the prompts are still registered, so each stream hears it before
            // its `Done`; the answers reach the agent only if it still reads.
            state.retire_all(&self.out);
            std::mem::take(&mut state.pending)
        };
        for (_, p) in pending {
            match p {
                // The caller reads the reason from `State::closed`.
                Pending::Call { tx, .. } => drop(tx),
                Pending::Load { tx } => drop(tx),
                Pending::Prompt { tx, .. } => {
                    let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!(
                        "connection closed: {reason}"
                    ))));
                }
            }
        }
        self.log.info(
            Component::Acp,
            format!("connection {} closed: {reason}", self.conn_id),
        );
        closed.send_replace(Some(reason));
    }

    fn handle_line(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let message: Value = if let Ok(Value::Object(map)) = serde_json::from_str(line) {
            Value::Object(map)
        } else {
            self.log.warn(
                Component::Acp,
                format!(
                    "agent stdout line is not JSON-RPC, skipped: {}",
                    clip(line, self.shared.settings.limits.clip_bytes)
                ),
            );
            return;
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null());
        match (method, id) {
            (Some(method), Some(id)) => {
                self.handle_request(method, id, &message, line.len());
            }
            (Some(method), None) => self.handle_notification(method, &message),
            (None, Some(id)) => self.handle_response(id, &message),
            (None, None) => self.log.warn(
                Component::Acp,
                format!(
                    "unrecognised message from the agent: {}",
                    clip(line, self.shared.settings.limits.clip_bytes)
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
        let pending = key.and_then(|k| {
            let mut state = self.shared.lock();
            if matches!(state.pending.get(&k), Some(Pending::Prompt { .. })) {
                // The agent finished the prompt without waiting for these answers. Retired in
                // the critical section that ends the prompt, so a reply sees one or the other.
                let withdrawn = state.retire(k, &self.out);
                if withdrawn > 0 {
                    self.log.info(
                        Component::Acp,
                        format!(
                            "prompt ended with {withdrawn} permission request(s) waiting; answered cancelled"
                        ),
                    );
                }
            }
            state.pending.remove(&k)
        });
        let Some(pending) = pending else {
            self.log.warn(
                Component::Acp,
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
                    self.log
                        .warn(Component::Acp, format!("{method} failed: {e}"));
                }
                let _ = tx.send(result);
            }
            Pending::Load { tx } => {
                // Summarise the replay once the last pending load is done, before its caller runs.
                let dropped = {
                    let mut state = self.shared.lock();
                    if state.loading() {
                        0
                    } else {
                        std::mem::take(&mut state.replay_dropped)
                    }
                };
                if dropped > 0 {
                    self.log.debug(
                        Component::Acp,
                        format!("dropped {dropped} replayed updates during session/load"),
                    );
                }
                let _ = tx.send(result.map(|_| dropped));
            }
            Pending::Prompt { session_id, tx, .. } => {
                let outcome = match result {
                    Ok(result) => prompt_outcome(&result),
                    Err(e) => TurnOutcome::Failed(format!("session/prompt failed: {e}")),
                };
                if let TurnOutcome::Failed(reason) = &outcome {
                    self.log.warn(
                        Component::Acp,
                        format!("prompt in {session_id} failed: {reason}"),
                    );
                }
                let _ = tx.send(TurnEvent::Done(outcome));
            }
        }
    }

    fn handle_request(&self, method: &str, id: &Value, message: &Value, wire_bytes: usize) {
        if method == ACP.methods.request_permission {
            return self.handle_permission(id, message, wire_bytes);
        }
        self.log.warn(
            Component::Acp,
            format!("agent called unsupported method {method}; answered method not found"),
        );
        let response = json!({
            "jsonrpc": RPC.jsonrpc,
            "id": id,
            "error": {"code": RPC.codes.method_not_found, "message": format!("Method not found: {method}")},
        });
        queue(&self.out, response.to_string());
    }

    /// Registers a `session/request_permission` and puts it on its prompt's stream, or answers
    /// it `cancelled` at once. Never waits: the answer comes later through
    /// [`AcpConnection::resolve_permission`]. Only the session id, the request key and the tool
    /// kind are logged.
    fn handle_permission(&self, id: &Value, message: &Value, wire_bytes: usize) {
        let limits = &self.shared.settings.limits;
        let method = &ACP.methods.request_permission;
        let params = message.get("params").unwrap_or(&Value::Null);
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let refuse = || {
            queue(&self.out, permission::cancelled(id).to_string());
        };

        // Registration, the stream event and retirement share this lock and the prompt's stream.
        let mut state = self.shared.lock();
        let Some((prompt, tx)) = state.live_prompt(session) else {
            drop(state);
            refuse();
            self.log.warn(
                Component::Acp,
                format!(
                    "{method} in {} outside a live prompt answered cancelled",
                    clip(session, limits.clip_bytes)
                ),
            );
            return;
        };
        if let Some(Pending::Prompt { cards, .. }) = state.pending.get_mut(&prompt)
            && let Some(asked) = params["toolCall"]["toolCallId"].as_str()
        {
            cards.asked.insert(asked.to_owned());
        }
        let Some(wire_id) = WireId::from_value(id, limits.clip_bytes) else {
            drop(state);
            refuse();
            self.log.warn(
                Component::Acp,
                format!("{method} in {session} answered cancelled: its request id is not usable"),
            );
            return;
        };
        if let Some(owner) = state.inbound.prompt_of(&wire_id) {
            // One answer cannot serve two requests, and the agent may wait for either: the id
            // is answered once, without granting, and the prompt that used it is stopped.
            let retired = state.cancel_prompt(owner, &self.out);
            drop(state);
            self.log.warn(
                Component::Acp,
                format!(
                    "{method} in {session} reused the id {wire_id} of a waiting request; {retired} request(s) answered cancelled and the prompt cancelled"
                ),
            );
            return;
        }
        if tx.is_closed() {
            // Nobody reads the prompt's stream, so nobody could ever answer.
            refuse();
            state.cancel_prompt(prompt, &self.out);
            drop(state);
            self.log.warn(
                Component::Acp,
                format!("{method} in {session} answered cancelled and the prompt cancelled: its stream has no reader"),
            );
            return;
        }
        let key = state.inbound.next_key(self.conn_id, wire_id);
        let request = match permission::validate(key.clone(), params, wire_bytes, limits) {
            Ok(request) => request,
            Err(rejection) => {
                drop(state);
                refuse();
                let line = format!("{method} {key} in {session} answered cancelled: {rejection}");
                match rejection {
                    permission::Rejection::Clarification => self.log.info(Component::Acp, line),
                    permission::Rejection::Invalid(_) => self.log.warn(Component::Acp, line),
                }
                return;
            }
        };
        if !state.inbound.admits(&request, limits) {
            // Before withdrawal, so Core retires approvals and stops for too many questions.
            let _ = tx.send(TurnEvent::PermissionOverflow);
            refuse();
            let retired = state.cancel_prompt(prompt, &self.out);
            drop(state);
            self.log.warn(
                Component::Acp,
                format!(
                    "{method} {key} in {session} ({}) is more than may wait at once; it and {retired} waiting request(s) answered cancelled and the prompt cancelled",
                    request.kind_label()
                ),
            );
            return;
        }
        self.watch_reader_once(&mut state, prompt, &tx);
        state.inbound.insert(prompt, request.clone());
        let _ = tx.send(TurnEvent::PermissionRequested(request));
    }

    /// The first request that waits on `prompt` starts [`watch_reader`]. Later requests of the
    /// same prompt share that watch. Dropping the prompt's registration ends it.
    fn watch_reader_once(
        &self,
        state: &mut State,
        prompt: u64,
        stream: &mpsc::UnboundedSender<TurnEvent>,
    ) {
        let Some(Pending::Prompt { watch, .. }) = state.pending.get_mut(&prompt) else {
            return;
        };
        if watch.is_some() {
            return;
        }
        let (ended_tx, ended) = oneshot::channel();
        *watch = Some(ended_tx);
        tokio::spawn(watch_reader(
            self.shared.clone(),
            self.out.clone(),
            self.log.clone(),
            prompt,
            stream.clone(),
            ended,
        ));
    }

    fn handle_notification(&self, method: &str, message: &Value) {
        if method != ACP.methods.session_update {
            self.log
                .debug(Component::Acp, format!("notification {method} ignored"));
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
        if state.loading() {
            state.replay_dropped += 1;
            return;
        }
        let mut prompt = state.pending.values_mut().find_map(|p| match p {
            Pending::Prompt {
                session_id: s,
                tx,
                cards,
                ..
            } if s == session_id => Some((tx, cards)),
            _ => None,
        });
        if let Some((_, cards)) = &mut prompt
            && let Some(id) = params["update"]["toolCallId"].as_str()
        {
            if kind == "tool_call" {
                cards.started.insert(id.to_owned());
            } else if kind == "tool_call_update" && cards.only_asked(id) {
                // Not progress of a tool: the question is already on the stream.
                self.log.debug(
                    Component::Acp,
                    format!("{kind} mirroring a permission request dropped"),
                );
                return;
            }
        }
        let event = self.classify(kind, &params);
        match (prompt, event) {
            (Some((tx, _)), Some(event)) => {
                let _ = tx.send(event);
            }
            (None, Some(_)) => self.log.debug(
                Component::Acp,
                format!("{kind} for {session_id} outside any operation, logged only"),
            ),
            (_, None) => {}
        }
    }

    fn classify(&self, kind: &str, params: &Value) -> Option<TurnEvent> {
        let update = &params["update"];
        match kind {
            "tool_call" | "tool_call_update" => {
                let id = update.get("toolCallId")?.as_str()?;
                // Unbounded until the engine shapes what the owner is shown of it and bounds it.
                let present = |name: &str| update.get(name).filter(|value| !value.is_null());
                let activity = ToolActivity {
                    id: id.to_owned(),
                    title: update
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    status: update
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    input: present("rawInput").cloned(),
                    output: present("rawOutput").or_else(|| present("content")).cloned(),
                };
                Some(if kind == "tool_call" {
                    TurnEvent::ToolStarted(activity)
                } else {
                    TurnEvent::ToolActivity(activity)
                })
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
                            Component::Acp,
                            format!(
                                "non-text {kind} ignored: {}",
                                clip(&content.to_string(), self.shared.settings.limits.clip_bytes)
                            ),
                        );
                        None
                    }
                }
            }
            "usage_update" => {
                if let (Some(used), Some(size)) = (
                    update.get("used").and_then(Value::as_u64),
                    update.get("size").and_then(Value::as_u64),
                ) {
                    Some(TurnEvent::Usage { used, size })
                } else {
                    self.log.warn(
                        Component::Acp,
                        format!(
                            "malformed usage_update ignored: {}",
                            clip(&update.to_string(), self.shared.settings.limits.clip_bytes)
                        ),
                    );
                    None
                }
            }
            _ => {
                // Known variants we do not stream (plans, user chunks, …) are
                // routine; anything the v1 schema does not know is worth a warning.
                if serde_json::from_value::<SessionNotification>(params.clone()).is_ok() {
                    self.log
                        .debug(Component::Acp, format!("{kind} update ignored"));
                } else {
                    self.log.warn(
                        Component::Acp,
                        format!(
                            "unknown session/update variant {kind:?} ignored: {}",
                            clip(&update.to_string(), self.shared.settings.limits.clip_bytes)
                        ),
                    );
                }
                None
            }
        }
    }
}

/// Runs while `prompt` has asked for permission: if the reader of its stream goes away, nobody
/// can answer any more, so what waits is answered `cancelled` and the prompt is cancelled. Ends
/// with the prompt (`ended` closes when its registration is dropped).
async fn watch_reader(
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Outgoing>,
    log: LogSink,
    prompt: u64,
    stream: mpsc::UnboundedSender<TurnEvent>,
    ended: oneshot::Receiver<()>,
) {
    tokio::select! {
        () = stream.closed() => {}
        _ = ended => return,
    }
    // Not kept past this point: the stream ends when its last sender is dropped.
    drop(stream);
    let retired = {
        let mut state = shared.lock();
        if state.inbound.prompts().contains(&prompt) {
            state.cancel_prompt(prompt, &out)
        } else {
            0
        }
    };
    if retired > 0 {
        log.warn(
            Component::Acp,
            format!(
                "the reader of a prompt's stream went away; {retired} permission request(s) answered cancelled and the prompt cancelled"
            ),
        );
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

pub(crate) fn tool_payload(value: Option<Value>, max_bytes: usize) -> Option<Value> {
    let value = value.filter(|value| !value.is_null())?;
    Some(if fits(&value, max_bytes) {
        value
    } else {
        Value::String("Tool payload exceeds the history size limit.".into())
    })
}

/// Whether `value` as JSON is at most `max_bytes`, without writing past the limit.
fn fits(value: &Value, max_bytes: usize) -> bool {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = (self.0.checked_sub(bytes.len()))
                .ok_or_else(|| std::io::Error::other("over the limit"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget(max_bytes), value).is_ok()
}

fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::from(ACP.protocol_version))
        .client_capabilities(ClientCapabilities::default())
        .client_info(Implementation::new(ACP.client_name, APP_VERSION))
}

#[cfg(test)]
pub(crate) mod tests;
