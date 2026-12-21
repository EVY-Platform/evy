//! ACP v1 client over stdio.
//!
//! # Design
//!
//! A hand-rolled newline-delimited JSON-RPC 2.0 client over the child's stdio. Outgoing messages
//! are built from the v1 types in `agent-client-protocol-schema`. EVY handles
//! transport and dispatch because the ordering contract below needs one task that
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
//!   [`TurnEvent::PermissionRequested`] and waits for [`AcpConnection::resolve_permission`]
//!   (see the `permission` module). Every stream event is pushed with the state lock held, and a request
//!   is retired in the same critical section that ends its prompt, so a decision racing the
//!   prompt's response either answers the request or learns that the prompt ended, never both,
//!   and nothing follows `Done`. A request past the pending limit is not registered: the stream
//!   gets [`TurnEvent::PermissionOverflow`] and then the requests already waiting are withdrawn.
//!   While a request waits, `tool_call_update`s for its tool call only mirror the question and
//!   are dropped; a `tool_call` start with that id still arrives.
//! - A permission request outside a live prompt (no prompt in that session, one being
//!   cancelled, a `session/load` in flight, the connection closing) is answered `cancelled` at
//!   once and goes to the log sink only.
//!
//! # Tolerance
//!
//! Extra fields anywhere (Hermes adds `usage` to prompt results), numeric or string request ids
//! from the agent, non-JSON stdout lines (logged, skipped), unknown stop reasons
//! (`Done(Failed)`), unknown notifications and update variants (logged). Our own request ids are
//! numbers; a response whose id is the same number as a string is accepted too.

mod permission;

use std::collections::HashMap;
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

use crate::api::{LogSink, ToolActivity};
use crate::config::{AcpSettings, Component};
use crate::contracts::{ACP, RPC};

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
    /// The prefix EVY put before each allowed command, for what the owner is shown.
    issued: permission::Issued,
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
        /// Dropped with the prompt, which ends the task watching for a dropped stream reader.
        watch: Option<oneshot::Sender<()>>,
    },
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
            // Fails only once stdin is closed, when nothing can be answered any more.
            let _ = out.send(Outgoing::Line(answer.to_string()));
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
            let _ = out.send(Outgoing::Line(line));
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
        let (line_tx, line_rx) = mpsc::unbounded_channel();

        tokio::spawn(write_loop(stdin, out_rx, log.clone()));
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
            .run(line_rx, exit_rx, closed_tx),
        );

        let mut conn = AcpConnection {
            id,
            shared,
            out: out_tx,
            closed_rx,
            kill: Mutex::new(Some(kill_tx)),
            pid,
            capabilities: Value::Null,
            log,
        };

        let request = initialize_request();
        let result = match tokio::time::timeout(
            settings.initialize_timeout,
            conn.call(ACP.methods.initialize, to_params(&request)?),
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
            Component::Acp,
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
            watch: None,
        };
        if let Err(e) = self.send_request(ACP.methods.session_prompt, params, pending) {
            let _ = tx.send(TurnEvent::Done(TurnOutcome::Failed(format!("{e:#}"))));
        }
        rx
    }

    /// EVY put `prefix` before `command` (the argument `field`) of the call `tool_call_id`:
    /// what the owner is shown of it, and of a question about its command, is without it.
    pub fn issued_prefix(&self, tool_call_id: &str, field: &str, prefix: &str, command: &str) {
        self.shared.lock().issued.insert(
            tool_call_id,
            permission::IssuedCommand {
                field: field.to_owned(),
                prefix: prefix.to_owned(),
                command: command.to_owned(),
            },
        );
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
                // Fails only after stdin was closed.
                Ok(line) => {
                    let _ = self.out.send(Outgoing::Line(line));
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
            if self.out.send(Outgoing::Line(answer.to_string())).is_err() {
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
        self.send_line(&request);
        Ok(())
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.send_request(method, params, Pending::Call { method, tx })?;
        finish_call(method, rx.await, &self.shared)
    }

    fn send_line(&self, message: &Value) {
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

async fn write_loop(
    mut stdin: ChildStdin,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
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
                    log.warn(Component::Acp, format!("writing to the agent failed: {e}"));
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
                () = &mut drain_deadline => break, // exited but stdout held open elsewhere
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
        let _ = self.out.send(Outgoing::Line(response.to_string()));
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
            let _ = self
                .out
                .send(Outgoing::Line(permission::cancelled(id).to_string()));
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
        let request =
            match permission::validate(key.clone(), params, wire_bytes, limits, &state.issued) {
                Ok(request) => request,
                Err(rejection) => {
                    drop(state);
                    refuse();
                    let line =
                        format!("{method} {key} in {session} answered cancelled: {rejection}");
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
        let event = self.classify(kind, &params, &mut state);
        let stream = state.pending.values().find_map(|p| match p {
            Pending::Prompt {
                session_id: s, tx, ..
            } if s == session_id => Some(tx),
            _ => None,
        });
        match (stream, event) {
            (Some(tx), Some(event)) => {
                let _ = tx.send(event);
            }
            (None, Some(_)) => self.log.debug(
                Component::Acp,
                format!("{kind} for {session_id} outside any operation, logged only"),
            ),
            (_, None) => {}
        }
    }

    fn classify(&self, kind: &str, params: &Value, state: &mut State) -> Option<TurnEvent> {
        let update = &params["update"];
        let clip_bytes = self.shared.settings.limits.clip_bytes;
        match kind {
            "tool_call" | "tool_call_update" => {
                let id = update.get("toolCallId")?.as_str()?;
                let session_id = params.get("sessionId").and_then(Value::as_str);
                if kind == "tool_call_update"
                    && state.inbound.mirrors(session_id.unwrap_or_default(), id)
                {
                    // A card for the question itself, not progress of a tool: the question is
                    // already on the stream, and the tool has not been allowed to run. A start
                    // with that id is a tool call all the same.
                    self.log.debug(
                        Component::Acp,
                        format!("{kind} mirroring a waiting permission request dropped"),
                    );
                    return None;
                }
                // What the owner is shown of a command EVY allowed: without its prefix, in the
                // command argument and the content's text, before either is bounded. Its title
                // is the command as the model wrote it: a runtime may title the call with its
                // own summary of the prefixed command (Hermes splits, drops and clips it), which
                // no longer holds the prefix to cut.
                let issued = state.issued.of_call(id);
                let raw_input = update.get("rawInput").map(|input| match issued {
                    Some(issued) => {
                        permission::issued::shown_input(input, &issued.field, &issued.prefix)
                    }
                    None => input.clone(),
                });
                let input = tool_payload(
                    raw_input.as_ref(),
                    self.shared.settings.limits.tool_payload_bytes,
                );
                let content = update.get("content").map(|content| match issued {
                    Some(issued) => permission::issued::shown_content(content, &issued.prefix),
                    None => content.clone(),
                });
                let output = tool_payload(
                    update
                        .get("rawOutput")
                        .filter(|value| !value.is_null())
                        .or(content.as_ref()),
                    self.shared.settings.limits.tool_payload_bytes,
                );
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(|t| match issued {
                        Some(issued) => issued.command.clone(),
                        None => t.to_owned(),
                    });
                let status = update.get("status").and_then(Value::as_str);
                if matches!(status, Some("completed" | "failed")) {
                    state.issued.remove(id);
                }
                let activity = ToolActivity {
                    id: id.to_owned(),
                    title: title.map(|t| clip(&t, clip_bytes)),
                    status: update
                        .get("status")
                        .and_then(Value::as_str)
                        .map(|t| clip(t, clip_bytes)),
                    input,
                    output,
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
                        format!("malformed usage_update ignored: {update}"),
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

fn tool_payload(value: Option<&Value>, max_bytes: usize) -> Option<Value> {
    let value = value.filter(|value| !value.is_null())?;
    Some(if value.to_string().len() <= max_bytes {
        value.clone()
    } else {
        Value::String("Tool payload exceeds the history size limit.".into())
    })
}

#[expect(
    clippy::string_slice,
    reason = "the loop above stops on a char boundary"
)]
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

fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::from(ACP.protocol_version))
        .client_capabilities(ClientCapabilities::default())
        .client_info(Implementation::new(ACP.client_name, crate::APP_VERSION))
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        stop_reasons: Vec<StopReasonCase>,
        initialize: InitializeCases,
        wire: WireCases,
        clip: ClipCase,
        permission: PermissionCases,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PermissionCases {
        session: String,
        other_session: String,
        cwd: String,
        /// The same digits as a number and as text: two different request ids.
        ids: WireIds,
        /// The `params` of an ordinary request in `session`.
        request: Value,
        tool_call: String,
        title: String,
        kind: String,
        preview: String,
        /// The id of the allowing option of `request`, and the result that selects it.
        allow: String,
        option_names: Vec<String>,
        selected: Value,
        prompt_done: Value,
        close_reason: String,
        /// A pending limit that lets two requests wait together.
        raised_cap: usize,
        tiny_preview_bytes: usize,
        issued: IssuedCase,
        tiny_budget_bytes: usize,
        small_request_bytes: usize,
        cases: Vec<ValidationCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct IssuedCase {
        #[serde(rename = "about")]
        _about: String,
        field: String,
        prefix: String,
        command: String,
        description: String,
        /// The other field of the raw input.
        other: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WireIds {
        number: Value,
        text: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ValidationCase {
        name: String,
        params: Value,
        /// `ok`, `invalid` or `clarification`.
        expect: String,
        preview: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StopReasonCase {
        response: Value,
        /// `end_turn`, `cancelled` or `failed`.
        outcome: String,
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
        permission_id: u64,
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
        #[allow(
            dead_code,
            reason = "deserialized only to accept the other test's data"
        )]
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
        let id = json!(wire.permission_id);
        assert_eq!(
            permission::cancelled(&id)["result"],
            wire.permission_cancelled
        );
    }

    #[test]
    fn clip_respects_char_boundaries() {
        let case = &FX.clip;
        let s = case.char.repeat(case.repeat);
        let c = clip(&s, case.limit);
        assert!(c.ends_with('…'));
        assert_eq!(c.chars().count(), case.kept_chars);
        assert_eq!(clip(&case.short, case.limit), case.short);
    }

    /// A connection without an agent: the test feeds the dispatcher the agent's lines in the
    /// order it wants and reads back what the client would have written.
    struct Wire {
        conn: AcpConnection,
        dispatcher: Dispatcher,
        written: mpsc::UnboundedReceiver<Outgoing>,
        logs: mpsc::UnboundedReceiver<crate::api::LogLine>,
        closed: watch::Sender<Option<String>>,
    }

    fn wire() -> Wire {
        wire_with(|_| {})
    }

    fn wire_with(adjust: impl FnOnce(&mut crate::config::limits::AcpLimits)) -> Wire {
        let settings = crate::config::Settings::defaults_with(|o| adjust(&mut o.limits.acp))
            .unwrap()
            .engine()
            .acp
            .clone();
        let shared = Shared::new(&settings);
        let (out, written) = mpsc::unbounded_channel();
        let (closed, closed_rx) = watch::channel(None);
        let (log, logs) = LogSink::channel();
        let id = ACP.first_connection_id;
        Wire {
            conn: AcpConnection {
                id,
                shared: shared.clone(),
                out: out.clone(),
                closed_rx,
                kill: Mutex::new(None),
                pid: None,
                capabilities: Value::Null,
                log: log.clone(),
            },
            dispatcher: Dispatcher {
                shared,
                out,
                log,
                conn_id: id,
            },
            written,
            logs,
            closed,
        }
    }

    impl Wire {
        fn feed(&self, message: &Value) {
            self.dispatcher.handle_line(&message.to_string());
        }

        /// Everything the client wrote since the last call.
        fn written(&mut self) -> Vec<Value> {
            let mut lines = Vec::new();
            while let Ok(Outgoing::Line(line)) = self.written.try_recv() {
                lines.push(serde_json::from_str(&line).unwrap());
            }
            lines
        }

        /// What the client answered to the agent's request `id` since the last call.
        fn answers(&mut self, id: &Value) -> Vec<Value> {
            self.written()
                .into_iter()
                .filter(|line| line.get("method").is_none() && line["id"] == *id)
                .map(|line| line["result"].clone())
                .collect()
        }

        fn prompt(&mut self, session: &str) -> (mpsc::UnboundedReceiver<TurnEvent>, Value) {
            let rx = self.conn.prompt(session, &FX.wire.prompt.text);
            let id = self.written().pop().unwrap()["id"].clone();
            (rx, id)
        }

        fn ask(&self, id: &Value, params: &Value) {
            self.feed(&json!({
                "jsonrpc": RPC.jsonrpc,
                "id": id,
                "method": ACP.methods.request_permission,
                "params": params,
            }));
        }

        fn respond(&self, id: &Value, result: &Value) {
            self.feed(&json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result}));
        }

        fn log_text(&mut self) -> String {
            let mut text = String::new();
            while let Ok(line) = self.logs.try_recv() {
                text.push_str(&line.to_string());
                text.push('\n');
            }
            text
        }
    }

    fn seen(rx: &mut mpsc::UnboundedReceiver<TurnEvent>) -> Vec<TurnEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    fn asked(rx: &mut mpsc::UnboundedReceiver<TurnEvent>) -> PermissionRequest {
        match seen(rx).as_slice() {
            [TurnEvent::PermissionRequested(request)] => request.clone(),
            other => panic!("expected one permission request, got {other:?}"),
        }
    }

    fn cancelled() -> Value {
        FX.wire.permission_cancelled.clone()
    }

    fn is_cancel_of(line: &Value, session: &str) -> bool {
        line["method"] == *ACP.methods.session_cancel && line["params"]["sessionId"] == session
    }

    #[test]
    fn permission_requests_are_validated() {
        let limits = crate::config::Settings::defaults().engine().acp.limits;
        let p = &FX.permission;
        for case in &p.cases {
            let mut inbound = permission::Inbound::default();
            let id = WireId::from_value(&p.ids.number, limits.clip_bytes).unwrap();
            let key = inbound.next_key(ACP.first_connection_id, id);
            let bytes = case.params.to_string().len();
            let result = permission::validate(
                key.clone(),
                &case.params,
                bytes,
                &limits,
                &permission::Issued::default(),
            );
            match (case.expect.as_str(), result) {
                ("ok", Ok(request)) => {
                    assert_eq!(request.key, key, "{}", case.name);
                    assert_eq!(request.session_id, p.session, "{}", case.name);
                    assert_eq!(
                        Some(&request.preview),
                        case.preview.as_ref(),
                        "{}",
                        case.name
                    );
                    assert!(!request.preview_clipped, "{}", case.name);
                }
                ("invalid", Err(permission::Rejection::Invalid(_)))
                | ("clarification", Err(permission::Rejection::Clarification)) => {}
                (want, got) => panic!("{}: want {want}, got {:?}", case.name, got.map(|_| ())),
            }
        }
    }

    #[test]
    fn permission_request_bounds() {
        let limits = crate::config::Settings::defaults().engine().acp.limits;
        let p = &FX.permission;
        let key = || {
            let id = WireId::from_value(&p.ids.text, limits.clip_bytes).unwrap();
            permission::Inbound::default().next_key(ACP.first_connection_id, id)
        };
        // Keeping what the request asks about for the matching of allowed calls changes
        // nothing for one over the size limit: it is refused as before.
        let over = limits.permission_request_bytes + 1;
        assert!(matches!(
            permission::validate(
                key(),
                &p.request,
                over,
                &limits,
                &permission::Issued::default()
            ),
            Err(permission::Rejection::Invalid(_))
        ));
        let kept = permission::validate(
            key(),
            &p.request,
            0,
            &limits,
            &permission::Issued::default(),
        )
        .unwrap();
        assert_eq!(
            kept.raw_input.as_ref(),
            Some(&p.request["toolCall"]["rawInput"])
        );
        assert!(kept.diffs.is_empty());
        let tight = crate::config::limits::AcpLimits {
            permission_preview_bytes: p.tiny_preview_bytes,
            ..limits
        };
        let request =
            permission::validate(key(), &p.request, 0, &tight, &permission::Issued::default())
                .unwrap();
        assert!(request.preview_clipped);
        assert!(p.preview.starts_with(request.preview.trim_end_matches('…')));
        assert!(request.preview.len() < p.preview.len() + '…'.len_utf8());

        let whole = permission::validate(
            key(),
            &p.request,
            0,
            &limits,
            &permission::Issued::default(),
        )
        .unwrap();
        let shown = p.title.len()
            + p.preview.len()
            + whole
                .options
                .iter()
                .map(|o| o.id.len() + o.name.len())
                .sum::<usize>();
        assert_eq!(whole.display_bytes(), shown);
        assert_eq!(whole.kind_label(), p.kind);
        assert!(WireId::from_value(&json!([p.ids.number]), limits.clip_bytes).is_none());
        assert!(WireId::from_value(&p.ids.text, 0).is_none());
    }

    /// Review finding 12: a question about a command EVY allowed shows the command without its
    /// prefix, in the title, the text and the raw input's command field, before the preview is
    /// bounded; the raw input EVY compares with the allowed call stays as sent.
    #[test]
    fn a_question_about_an_allowed_command_shows_it_without_the_prefix() {
        let limits = crate::config::Settings::defaults().engine().acp.limits;
        let (p, case) = (&FX.permission, &FX.permission.issued);
        let sent = format!("{}{}", case.prefix, case.command);
        let mut params = p.request.clone();
        params["toolCall"]["title"] = json!(format!("{}: {sent}", case.description));
        params["toolCall"]["content"] = json!([{"type": "content", "content": {
            "type": "text", "text": format!("{}\n$ {sent}", case.description)}}]);
        let raw = json!({&case.field: sent, &case.other: case.description});
        params["toolCall"]["rawInput"] = raw.clone();
        let mut issued = permission::Issued::default();
        issued.insert(
            &p.tool_call,
            permission::IssuedCommand {
                field: case.field.clone(),
                prefix: case.prefix.clone(),
                command: case.command.clone(),
            },
        );
        let tight = crate::config::limits::AcpLimits {
            permission_preview_bytes: case.prefix.len(),
            ..limits
        };
        let id = WireId::from_value(&p.ids.text, limits.clip_bytes).unwrap();
        let key = permission::Inbound::default().next_key(ACP.first_connection_id, id);
        let request = permission::validate(key, &params, 0, &tight, &issued).unwrap();
        assert!(!request.preview_clipped, "{}", request.preview);
        assert!(
            !request.preview.contains(&case.prefix),
            "{}",
            request.preview
        );
        assert!(
            (request.preview).starts_with(&format!("{}\n$ {}\n", case.description, case.command)),
            "{}",
            request.preview
        );
        assert_eq!(
            request.title,
            Some(format!("{}: {}", case.description, case.command))
        );
        assert_eq!(request.raw_input, Some(raw));
    }

    #[tokio::test]
    async fn permission_text_stays_out_of_debug_and_logs() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, prompt) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let request = asked(&mut rx);
        assert_eq!(request.tool_call_id, p.tool_call);
        assert_eq!(request.title.as_deref(), Some(p.title.as_str()));
        assert_eq!(request.preview, p.preview);
        let allow = PermissionReply::Selected(p.allow.clone());
        let debug = format!(
            "{:?} {allow:?}",
            TurnEvent::PermissionRequested(request.clone())
        );
        w.conn.resolve_permission(&request.key, allow).unwrap();
        w.respond(&prompt, &p.prompt_done);
        let logs = w.log_text();
        assert!(logs.contains(&request.key.to_string()), "{logs}");
        assert!(logs.contains(&p.kind), "{logs}");
        for text in [&debug, &logs] {
            for hidden in [&p.title, &p.preview, &p.allow]
                .into_iter()
                .chain(&p.option_names)
            {
                assert!(!text.contains(hidden.as_str()), "{hidden:?} in {text}");
            }
        }
    }

    #[tokio::test]
    async fn permission_ids_keep_their_type() {
        let p = &FX.permission;
        let mut w = wire_with(|limits| limits.pending_permissions = p.raised_cap);
        let (mut rx, _prompt) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        w.ask(&p.ids.text, &p.request);
        let events = seen(&mut rx);
        let [
            TurnEvent::PermissionRequested(number),
            TurnEvent::PermissionRequested(text),
        ] = events.as_slice()
        else {
            panic!("expected two requests, got {events:?}");
        };
        assert_ne!(number.key, text.key);
        assert!(matches!(number.key.wire_id(), WireId::Number(_)));
        assert!(matches!(text.key.wire_id(), WireId::Text(_)));

        w.conn
            .resolve_permission(&text.key, PermissionReply::Cancelled)
            .unwrap();
        assert_eq!(w.answers(&p.ids.text), [cancelled()]);
        w.conn
            .resolve_permission(&number.key, PermissionReply::Selected(p.allow.clone()))
            .unwrap();
        let written = w.written();
        assert_eq!(written.len(), 1, "{written:?}");
        assert_eq!(written[0]["id"], p.ids.number);
        assert_eq!(written[0]["result"], p.selected);
    }

    /// The decision is made right before the agent's final response is handled: the request is
    /// answered as decided, and the prompt's end has nothing left to withdraw.
    #[tokio::test]
    async fn decision_just_before_the_final_response() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, prompt) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let request = asked(&mut rx);
        let allow = PermissionReply::Selected(p.allow.clone());
        assert_eq!(
            w.conn.resolve_permission(&request.key, allow.clone()),
            Ok(())
        );
        w.respond(&prompt, &p.prompt_done);
        assert_eq!(seen(&mut rx), [TurnEvent::Done(TurnOutcome::EndTurn)]);
        assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
        assert_eq!(
            w.conn.resolve_permission(&request.key, allow),
            Err(ResolveError::PromptEnded)
        );
        assert!(w.written().is_empty());
    }

    /// The agent's final response is handled right before the decision: the request was
    /// withdrawn ahead of `Done` and answered `cancelled` once; the decision is refused.
    #[tokio::test]
    async fn decision_just_after_the_final_response() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, prompt) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let request = asked(&mut rx);
        w.respond(&prompt, &p.prompt_done);
        assert_eq!(
            w.conn
                .resolve_permission(&request.key, PermissionReply::Selected(p.allow.clone())),
            Err(ResolveError::PromptEnded)
        );
        assert_eq!(
            seen(&mut rx),
            [
                TurnEvent::PermissionWithdrawn(request.key),
                TurnEvent::Done(TurnOutcome::EndTurn)
            ]
        );
        assert_eq!(w.answers(&p.ids.number), [cancelled()]);
    }

    #[tokio::test]
    async fn permission_outside_a_live_prompt_is_cancelled_at_once() {
        let p = &FX.permission;
        let mut w = wire();
        w.ask(&p.ids.number, &p.request);
        assert_eq!(w.answers(&p.ids.number), [cancelled()]);

        let (mut other, _) = w.prompt(&p.other_session);
        w.ask(&p.ids.number, &p.request);
        assert_eq!(w.answers(&p.ids.number), [cancelled()]);
        assert!(seen(&mut other).is_empty());

        let (mut rx, _) = w.prompt(&p.session);
        w.conn.cancel(&p.session);
        assert!(w.written().iter().any(|l| is_cancel_of(l, &p.session)));
        w.ask(&p.ids.number, &p.request);
        assert_eq!(w.answers(&p.ids.number), [cancelled()]);
        assert!(seen(&mut rx).is_empty());

        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        let load = w.conn.load_session(&p.other_session, &p.cwd);
        assert!(tokio::time::timeout(Duration::ZERO, load).await.is_err());
        w.ask(&p.ids.text, &p.request);
        assert_eq!(w.answers(&p.ids.text), [cancelled()]);
        assert!(seen(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn reused_wire_id_is_answered_once() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let first = asked(&mut rx);
        w.ask(&p.ids.number, &p.request);
        assert_eq!(seen(&mut rx), [TurnEvent::PermissionWithdrawn(first.key)]);
        let written = w.written();
        assert_eq!(written.len(), 2, "{written:?}");
        assert!(is_cancel_of(&written[0], &p.session), "{written:?}");
        assert_eq!(written[1]["id"], p.ids.number);
        assert_eq!(written[1]["result"], cancelled());

        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        let allow = PermissionReply::Selected(p.allow.clone());
        w.ask(&p.ids.number, &p.request);
        let first = asked(&mut rx);
        w.conn
            .resolve_permission(&first.key, allow.clone())
            .unwrap();
        w.ask(&p.ids.number, &p.request);
        let second = asked(&mut rx);
        assert_ne!(first.key, second.key);
        assert_eq!(first.key.wire_id(), second.key.wire_id());
        assert_eq!(
            w.conn.resolve_permission(&first.key, allow.clone()),
            Err(ResolveError::AlreadyAnswered)
        );
        assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
        assert_eq!(w.conn.resolve_permission(&second.key, allow), Ok(()));
        assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
    }

    /// A second request over the pending limit is signalled before the one already waiting
    /// is withdrawn. The new request is answered first, then the prompt is cancelled.
    #[tokio::test]
    async fn overflow_is_signalled_before_withdrawal() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let first = asked(&mut rx);
        w.ask(&p.ids.text, &p.request);
        assert_eq!(
            seen(&mut rx),
            [
                TurnEvent::PermissionOverflow,
                TurnEvent::PermissionWithdrawn(first.key),
            ]
        );
        let written = w.written();
        assert_eq!(written.len(), 3, "{written:?}");
        assert_eq!(written[0]["id"], p.ids.text);
        assert_eq!(written[0]["result"], cancelled());
        assert!(is_cancel_of(&written[1], &p.session), "{written:?}");
        assert_eq!(written[2]["id"], p.ids.number);
        assert_eq!(written[2]["result"], cancelled());
    }

    #[tokio::test]
    async fn permission_over_the_byte_bounds_is_refused() {
        let p = &FX.permission;
        let mut w = wire_with(|limits| limits.pending_permission_bytes = p.tiny_budget_bytes);
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        // Not registered. Core still hears the overflow before the prompt is cancelled.
        assert_eq!(seen(&mut rx), [TurnEvent::PermissionOverflow]);
        let written = w.written();
        assert_eq!(written.len(), 2, "{written:?}");
        assert_eq!(written[0]["result"], cancelled());
        assert!(is_cancel_of(&written[1], &p.session), "{written:?}");

        let mut w = wire_with(|limits| limits.permission_request_bytes = p.small_request_bytes);
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        assert!(seen(&mut rx).is_empty());
        // The agent has its answer, so the prompt goes on.
        let written = w.written();
        assert_eq!(written.len(), 1, "{written:?}");
        assert_eq!(written[0]["result"], cancelled());
    }

    /// A `session/load` answers what still waits before the load request is written.
    #[tokio::test]
    async fn load_retires_waiting_permission_requests() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let request = asked(&mut rx);
        let load = w.conn.load_session(&p.other_session, &p.cwd);
        assert!(tokio::time::timeout(Duration::ZERO, load).await.is_err());
        assert_eq!(
            seen(&mut rx),
            [TurnEvent::PermissionWithdrawn(request.key.clone())]
        );
        let written = w.written();
        assert_eq!(written.len(), 2, "{written:?}");
        assert_eq!(written[0]["id"], p.ids.number);
        assert_eq!(written[0]["result"], cancelled());
        assert_eq!(written[1]["method"], *ACP.methods.session_load);
        assert_eq!(
            w.conn
                .resolve_permission(&request.key, PermissionReply::Cancelled),
            Err(ResolveError::PromptEnded)
        );
    }

    /// The connection closes with a request waiting: withdrawn, then the one `Done`.
    #[tokio::test]
    async fn close_withdraws_waiting_permission_requests() {
        let p = &FX.permission;
        let mut w = wire();
        let (mut rx, _) = w.prompt(&p.session);
        w.ask(&p.ids.number, &p.request);
        let request = asked(&mut rx);
        w.dispatcher.finish(p.close_reason.clone(), &w.closed);
        let events = seen(&mut rx);
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(
            events[0],
            TurnEvent::PermissionWithdrawn(request.key.clone())
        );
        assert!(
            matches!(&events[1], TurnEvent::Done(TurnOutcome::Failed(reason)) if reason.contains(&p.close_reason)),
            "{events:?}"
        );
        assert_eq!(w.answers(&p.ids.number), [cancelled()]);
        assert_eq!(
            w.conn
                .resolve_permission(&request.key, PermissionReply::Selected(p.allow.clone())),
            Err(ResolveError::PromptEnded)
        );
        assert!(w.written().is_empty());
    }

    /// The ACP and JSON-RPC values the host uses (`config/fixtures/host/compat/rpc.json`).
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
