//! ACP v1 client over stdio: newline-delimited JSON-RPC 2.0 with an agent child process. Outgoing
//! messages are built from the v1 types in `agent-client-protocol-schema`.
//!
//! The `agent-client-protocol` crate could keep the wire order too (`on_receiving_result`) and hand
//! over values its types do not know (`UntypedMessage`). EVY keeps its own client for one lock:
//! answering a permission request and ending its prompt exclude each other because the client's own
//! requests, the agent's waiting requests and the order of outgoing lines all change under it. The
//! crate keeps its pending requests and its outgoing queue to itself.
//!
//! What a prompt's stream carries and in which order is on [`TurnEvent`]; where each message of the
//! agent goes is on `Dispatcher` and its handlers.

mod child;
mod error;
mod handshake;
mod permission;
mod steering;

use std::collections::HashMap;
use std::fmt;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    CancelNotification, CloseSessionRequest, ContentBlock, ListSessionsRequest, LoadSessionRequest,
    NewSessionRequest, PromptRequest, SessionNotification, TextContent,
};
use anyhow::{Context, Result, anyhow, bail};
use evy_contracts::record::ToolActivity;
use evy_contracts::{ACP, RPC};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::channel;
use crate::config::{AcpSettings, Component};
use crate::log::LogSink;
use crate::text::clip;
use child::{Outgoing, forward_stderr, queue, read_lines, wait_child, write_loop};
use error::RpcError;
use handshake::{initialize_request, parse_initialize};
use steering::{Answer, Steer};

pub use error::AgentError;
pub use handshake::AgentInfo;
pub use permission::{
    NativeDiff, PermissionChoice, PermissionOptionKind, PermissionReply, PermissionRequest,
    RequestKey, ResolveError, ToolKind, WireId,
};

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
    /// Cancelling it makes the waiter task kill the child.
    kill: CancellationToken,
    pid: Option<u32>,
    capabilities: Value,
    /// The agent takes `_session/steering`.
    steering: bool,
    log: LogSink,
}

/// Connections opened so far in this process; ids count from `evy_contracts::ACP.first_connection_id`.
static CONNECTIONS_OPENED: LazyLock<AtomicU64> = LazyLock::new(AtomicU64::default);

/// State shared between the public API (which registers requests) and the dispatcher (which
/// completes them). Never locked across an `.await`.
struct Shared {
    state: Mutex<State>,
    settings: AcpSettings,
}

/// What the client and the agent wait for. The order of outgoing lines changes under the same lock:
/// a line that answers or cancels something is queued with the lock held.
#[derive(Default)]
struct State {
    next_request_id: u64,
    calls: HashMap<u64, Call>,
    /// The one `session/load` or `session/prompt` in flight, with its request id.
    /// A second one is refused with an error until the agent answered the first.
    operation: Option<(u64, Operation)>,
    /// The second `session/prompt` sent to steer the one in `operation`, with its request id, until
    /// it is known what became of it.
    steer: Option<(u64, Steer<TurnEvent>)>,
    /// Set once by the dispatcher when the connection is finished.
    closed: Option<String>,
    /// `shutdown` began: stdin is closing, so nothing more can be answered.
    closing: bool,
    /// The permission requests of the prompt in `operation` that wait for a reply.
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

/// A request of the client's own that the agent has not answered.
enum Pending {
    Call(Call),
    Operation(Operation),
    Steer(Steer<TurnEvent>),
}

/// What became of a message sent to steer the task in hand ([`AcpConnection::steer_by_method`],
/// [`AcpConnection::steer_by_command`]).
#[derive(Debug)]
pub enum Steered {
    /// The running turn has the message; its reply goes on in that turn's stream.
    Taken,
    /// No turn runs that could take it, and the agent did not keep it.
    NotRunning,
    /// The agent kept the message and runs it by itself as its next prompt, so it must not be sent
    /// again. This is that prompt's stream, the same as [`AcpConnection::prompt`] gives. It holds
    /// the connection's one prompt from before the `Done` of the steered one. Without any reply in
    /// it, the turn that ended had the message after all.
    Held(PromptStream),
    /// The agent did not confirm that it took the message. The log has the reason.
    Refused,
}

struct Call {
    method: &'static str,
    tx: oneshot::Sender<std::result::Result<Value, RpcError>>,
}

/// A request that decides where a `session/update` goes, so only one is in flight at a time.
enum Operation {
    /// `session/load`: every `session/update` until its answer is replay.
    Load {
        /// Replayed updates dropped so far.
        dropped: u64,
        /// Answered with `dropped`.
        tx: oneshot::Sender<std::result::Result<u64, RpcError>>,
    },
    Prompt(Prompt),
}

impl Operation {
    fn method(&self) -> &'static str {
        match self {
            Operation::Load { .. } => ACP.methods.session_load,
            Operation::Prompt(_) => ACP.methods.session_prompt,
        }
    }
}

/// `session/prompt`: updates for `session_id` go to `tx`, then `Done`.
///
/// Every event but `Done` is pushed with the state lock held. The prompt's permission requests are
/// retired and its registration removed in one critical section, and `Done` is sent after it, so
/// `Done` follows every update that preceded the response on the wire, and nothing follows `Done`.
struct Prompt {
    session_id: String,
    tx: mpsc::UnboundedSender<TurnEvent>,
    /// `session/cancel` was sent: permission requests are answered `cancelled` on arrival.
    cancelled: bool,
    cards: permission::Cards,
    /// For a held steering message: the notice that would say it was taken after all.
    notice: Option<String>,
}

impl State {
    fn prompt(&mut self) -> Option<&mut Prompt> {
        match &mut self.operation {
            Some((_, Operation::Prompt(prompt))) => Some(prompt),
            _ => None,
        }
    }

    /// The prompt in flight, while permission requests can still be answered for it.
    fn live_prompt(&mut self) -> Option<&mut Prompt> {
        if self.closing || self.closed.is_some() {
            return None;
        }
        self.prompt().filter(|prompt| !prompt.cancelled)
    }

    /// Takes the request `id` out, now that the agent answered it.
    fn take_pending(&mut self, id: u64) -> Option<Pending> {
        if let Some((_, operation)) = self.operation.take_if(|(running, _)| *running == id) {
            return Some(Pending::Operation(operation));
        }
        if let Some((_, steer)) = self.steer.take_if(|(sent, _)| *sent == id) {
            return Some(Pending::Steer(steer));
        }
        self.calls.remove(&id).map(Pending::Call)
    }

    /// Whether `text`, a message chunk in `session_id`, is the notice that the steering message was
    /// taken. It answers the steer, whose request then only waits for its empty response.
    fn takes_notice(&mut self, session_id: &str, text: &str) -> bool {
        let noticed = |(_, steer): &mut (u64, Steer<TurnEvent>)| steer.noticed(session_id, text);
        if let Some((id, steer)) = self.steer.take_if(noticed) {
            channel::answer(steer.answer, Answer::Taken);
            let method = ACP.methods.session_prompt;
            let (tx, _) = oneshot::channel();
            self.calls.insert(id, Call { method, tx });
            return true;
        }
        // A turn that was stopped can end before the notice of the message it had taken arrives.
        self.prompt().is_some_and(|prompt| {
            prompt.session_id == session_id
                && (prompt.notice.as_ref()).is_some_and(|notice| text.starts_with(notice))
        })
    }

    /// The prompt in flight ended without the notice for its steering message, so the agent runs
    /// that message next: its request becomes the prompt in flight. Returns whom to tell.
    fn hold_steer(&mut self) -> Option<oneshot::Sender<Answer>> {
        let (id, steer) = self.steer.take()?;
        let prompt = Prompt {
            session_id: steer.session_id,
            tx: steer.events,
            cancelled: false,
            cards: permission::Cards::default(),
            notice: Some(steer.notice),
        };
        self.operation = Some((id, Operation::Prompt(prompt)));
        Some(steer.answer)
    }

    /// Answers every waiting permission request with `cancelled` and tells the stream of the
    /// prompt that asked (while the prompt is still registered). Returns how many there were.
    fn retire(&mut self, out: &mpsc::UnboundedSender<Outgoing>) -> usize {
        let retired = self.inbound.retire();
        let stream = self.prompt().map(|prompt| &prompt.tx);
        for request in &retired {
            let answer = permission::cancelled(&request.key.wire_id().to_value());
            queue(out, answer.to_string());
            if let Some(tx) = stream {
                channel::tell(tx, TurnEvent::PermissionWithdrawn(request.key.clone()));
            }
        }
        retired.len()
    }

    /// Sends `session/cancel` for the prompt in flight and retires its permission requests;
    /// requests that arrive for it afterwards are answered `cancelled` at once.
    fn cancel_prompt(&mut self, out: &mpsc::UnboundedSender<Outgoing>) -> usize {
        let Some(prompt) = self.prompt() else {
            return 0;
        };
        prompt.cancelled = true;
        if let Ok(line) = cancel_line(&prompt.session_id) {
            queue(out, line);
        }
        self.retire(out)
    }
}

/// The ordered events of one prompt (see [`TurnEvent`]).
///
/// Dropping it while a permission request waits answers the request `cancelled` and cancels the
/// prompt, since nobody could answer any more. Dropping it otherwise leaves the prompt running
/// unread, and its next permission request does the same.
pub struct PromptStream {
    rx: mpsc::UnboundedReceiver<TurnEvent>,
    /// `None` when the prompt was never sent.
    sent: Option<SentPrompt>,
}

/// What a [`PromptStream`] needs to act on its prompt.
struct SentPrompt {
    id: u64,
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<Outgoing>,
    log: LogSink,
}

impl PromptStream {
    /// The next event, or `None` after `Done`. Cancel-safe.
    pub async fn recv(&mut self) -> Option<TurnEvent> {
        self.rx.recv().await
    }
}

impl fmt::Debug for PromptStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptStream")
            .field("request_id", &self.sent.as_ref().map(|sent| sent.id))
            .finish_non_exhaustive()
    }
}

impl Drop for PromptStream {
    fn drop(&mut self) {
        let Some(sent) = &self.sent else {
            return;
        };
        let retired = {
            let mut state = sent.shared.lock();
            // Closed with the lock held: a permission request handled after this sees that nobody
            // reads the stream, and one handled before it is waiting here.
            self.rx.close();
            let running = (state.operation.as_ref()).is_some_and(|(id, _)| *id == sent.id);
            if running && state.inbound.any_waiting() {
                state.cancel_prompt(&sent.out)
            } else {
                0
            }
        };
        if retired > 0 {
            sent.log.warn(
                Component::Acp,
                format!(
                    "the reader of a prompt's stream went away; {retired} permission request(s) answered cancelled and the prompt cancelled"
                ),
            );
        }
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
        conn.steering = steering::advertised(&result);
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
        let kill = CancellationToken::new();
        let (exit_tx, exit_rx) = oneshot::channel();
        let (write_failed_tx, write_failed_rx) = oneshot::channel();
        let (line_tx, line_rx) = mpsc::unbounded_channel();

        tokio::spawn(write_loop(stdin, out_rx, write_failed_tx, log.clone()));
        tokio::spawn(read_lines(stdout, line_tx, log.clone()));
        tokio::spawn(forward_stderr(stderr, log.clone()));
        tokio::spawn(wait_child(child, kill.clone(), exit_tx));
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
            kill,
            pid,
            capabilities: Value::Null,
            steering: false,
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
    /// dropped. Returns once the agent answered, with the number of replayed updates dropped.
    /// Fails, sending nothing, while another load or a prompt is in flight.
    pub async fn load_session(&self, session_id: &str, cwd: &str) -> Result<u64> {
        let params = to_params(
            &LoadSessionRequest::new(session_id.to_owned(), cwd).mcp_servers(Vec::new()),
        )?;
        let (tx, rx) = oneshot::channel();
        let load = Operation::Load { dropped: 0, tx };
        self.send_request(ACP.methods.session_load, params, Pending::Operation(load))?;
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
    /// errors arrive as `Done(Failed(..))`, also when a load or another prompt is in flight.
    pub fn prompt(&self, session_id: &str, text: &str) -> PromptStream {
        let (tx, rx) = mpsc::unbounded_channel();
        let prompt = Prompt {
            session_id: session_id.to_owned(),
            tx: tx.clone(),
            cancelled: false,
            cards: permission::Cards::default(),
            notice: None,
        };
        let sent = prompt_params(session_id, text).and_then(|params| {
            let pending = Pending::Operation(Operation::Prompt(prompt));
            self.send_request(ACP.methods.session_prompt, params, pending)
        });
        let sent = match sent {
            Ok(id) => Some(self.sent_prompt(id)),
            Err(e) => {
                channel::tell(&tx, TurnEvent::Done(TurnOutcome::Failed(format!("{e:#}"))));
                None
            }
        };
        PromptStream { rx, sent }
    }

    fn sent_prompt(&self, id: u64) -> SentPrompt {
        SentPrompt {
            id,
            shared: self.shared.clone(),
            out: self.out.clone(),
            log: self.log.clone(),
        }
    }

    /// Steers the turn running in `session_id` with the `_session/steering` extension method.
    /// [`Steered::Refused`], sending nothing, if the agent did not advertise it. Never
    /// [`Steered::Held`]: the agent is asked to keep nothing when no turn runs.
    pub async fn steer_by_method(&self, session_id: &str, text: &str) -> Steered {
        if !self.steering {
            return self.refused_steer(session_id, "not_advertised");
        }
        let method = ACP.methods.session_steering;
        match self.call(method, steering::request(session_id, text)).await {
            Ok(result) => match steering::Outcome::of(&result) {
                steering::Outcome::Injected => Steered::Taken,
                steering::Outcome::PromptRequired => Steered::NotRunning,
                steering::Outcome::Failed => self.refused_steer(session_id, "failed"),
                steering::Outcome::Unknown => self.refused_steer(session_id, "unknown_outcome"),
            },
            Err(_) => self.refused_steer(session_id, "request_failed"),
        }
    }

    /// Steers the turn running in `session_id` with a second `session/prompt` holding `command`,
    /// for an agent that answers it with a message starting with `notice` once the turn has it.
    /// The notice never reaches a stream. Known at the latest when the running turn ends, before
    /// its `Done`. One at a time: another meanwhile is [`Steered::Refused`].
    ///
    /// Sends nothing when no turn runs there or it is being cancelled: the agent would run the
    /// message as a prompt of its own.
    pub async fn steer_by_command(&self, session_id: &str, command: &str, notice: &str) -> Steered {
        let Ok(params) = prompt_params(session_id, command) else {
            return self.refused_steer(session_id, "not_encoded");
        };
        let (events, rx) = mpsc::unbounded_channel();
        let (answer, answered) = oneshot::channel();
        let steer = Steer {
            session_id: session_id.to_owned(),
            notice: notice.to_owned(),
            events,
            answer,
        };
        let id = {
            // Checked and sent under one lock, so the turn cannot end in between.
            let mut state = self.shared.lock();
            if (state.live_prompt()).is_none_or(|prompt| prompt.session_id != session_id) {
                return Steered::NotRunning;
            }
            let pending = Pending::Steer(steer);
            match self.send_locked(&mut state, ACP.methods.session_prompt, params, pending) {
                Ok(id) => id,
                Err(_) => return self.refused_steer(session_id, "steer_in_flight"),
            }
        };
        let sent = Some(self.sent_prompt(id));
        let stream = PromptStream { rx, sent };
        match answered.await {
            Ok(Answer::Taken) => Steered::Taken,
            Ok(Answer::Held) => Steered::Held(stream),
            Ok(Answer::Unconfirmed) => self.refused_steer(session_id, "not_confirmed"),
            Err(_) => self.refused_steer(session_id, "connection_closed"),
        }
    }

    /// Logs why by `reason` alone: the message is the owner's.
    fn refused_steer(&self, session_id: &str, reason: &str) -> Steered {
        let line = format!("steering in {session_id} refused: {reason}");
        self.log.warn(Component::Acp, line);
        Steered::Refused
    }

    /// Send the `session/cancel` notification. The prompt's stream then ends with
    /// `Done(Cancelled)` (or whatever the agent answers). Permission requests waiting in that
    /// session are answered `cancelled` and withdrawn from the stream first, and any that still
    /// arrive for the prompt are answered `cancelled` at once.
    pub fn cancel(&self, session_id: &str) {
        let mut state = self.shared.lock();
        if (state.prompt()).is_none_or(|prompt| prompt.session_id != session_id) {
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
        let retired = state.cancel_prompt(&self.out);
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
            let live = state.live_prompt().is_some();
            let (request, outcome) = state.inbound.resolve(self.id, key, &reply, live)?;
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

    /// Whether [`Self::closed`] resolves, or is about to: known by the time the close ends a prompt.
    pub fn is_closed(&self) -> bool {
        self.shared.lock().closed.is_some()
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
            state.retire(&self.out);
        }
        channel::tell(&self.out, Outgoing::CloseStdin);
        let stopped = if tokio::time::timeout(grace, self.closed()).await.is_err() {
            self.log.warn(
                Component::Acp,
                format!(
                    "connection {}: agent still running {}ms after stdin closed; killing it",
                    self.id,
                    grace.as_millis()
                ),
            );
            self.kill.cancel();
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
        self.kill.cancel();
        stopped
    }

    /// Registers `pending` under a fresh id, then queues the request (registration first, so the
    /// response can never arrive before the dispatcher knows the id). Returns the id.
    fn send_request(&self, method: &str, params: Value, pending: Pending) -> Result<u64> {
        self.send_locked(&mut self.shared.lock(), method, params, pending)
    }

    fn send_locked(
        &self,
        state: &mut State,
        method: &str,
        params: Value,
        pending: Pending,
    ) -> Result<u64> {
        if let Some(reason) = &state.closed {
            bail!("{method}: connection closed: {reason}");
        }
        if state.closing {
            bail!("{method}: connection closing");
        }
        let id = state.next_request_id;
        match pending {
            Pending::Call(call) => {
                state.calls.insert(id, call);
            }
            Pending::Operation(operation) => {
                if let Some((_, running)) = &state.operation {
                    bail!(
                        "{method}: refused while {} is in flight on this connection",
                        running.method()
                    );
                }
                state.operation = Some((id, operation));
            }
            Pending::Steer(steer) => {
                if state.steer.is_some() {
                    bail!("{method}: refused while another steering message is in flight");
                }
                state.steer = Some((id, steer));
            }
        }
        state.next_request_id += 1;
        let mut request = json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": method});
        request["params"] = params;
        queue(&self.out, request.to_string());
        Ok(id)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.send_request(method, params, Pending::Call(Call { method, tx }))?;
        finish_call(method, rx.await, &self.shared)
    }
}

impl Drop for AcpConnection {
    fn drop(&mut self) {
        self.kill.cancel();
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

/// `session/prompt` with one text block.
fn prompt_params(session_id: &str, text: &str) -> Result<Value> {
    let block = ContentBlock::Text(TextContent::new(text));
    to_params(&PromptRequest::new(session_id.to_owned(), vec![block]))
}

/// The one task that handles the agent's messages, in wire order, and makes every state transition
/// they cause.
///
/// It tolerates extra fields anywhere (Hermes adds `usage` to prompt results), numeric or string
/// request ids, lines that are not JSON (logged and skipped) and unknown stop reasons
/// (`Done(Failed)`).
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
        #[expect(
            clippy::disallowed_methods,
            reason = "the deadline of the select below, set once the agent exits or stops reading"
        )]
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
        let (calls, steer, operation) = {
            let mut state = self.shared.lock();
            state.closed = Some(reason.clone());
            // Withdrawn while the prompt is still registered, so its stream hears it before its
            // `Done`; the answers reach the agent only if it still reads.
            state.retire(&self.out);
            (
                std::mem::take(&mut state.calls),
                state.steer.take(),
                state.operation.take(),
            )
        };
        // Callers of a call or a load read the reason from `State::closed`.
        drop((calls, steer));
        if let Some((_, Operation::Prompt(prompt))) = operation {
            channel::tell(
                &prompt.tx,
                TurnEvent::Done(TurnOutcome::Failed(format!("connection closed: {reason}"))),
            );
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

    /// The client's own request ids are numbers; a response whose id is the same number as a string
    /// is accepted too.
    fn handle_response(&self, id: &Value, message: &Value) {
        let key = match id {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        };
        let mut held = None;
        let pending = key.and_then(|k| {
            let mut state = self.shared.lock();
            let ends_prompt =
                matches!(&state.operation, Some((id, Operation::Prompt(_))) if *id == k);
            if ends_prompt {
                // The agent finished the prompt without waiting for these answers. Retired in
                // the critical section that ends the prompt, so a reply sees one or the other.
                let withdrawn = state.retire(&self.out);
                if withdrawn > 0 {
                    self.log.info(
                        Component::Acp,
                        format!(
                            "prompt ended with {withdrawn} permission request(s) waiting; answered cancelled"
                        ),
                    );
                }
            }
            let pending = state.take_pending(k);
            if ends_prompt {
                held = state.hold_steer();
            }
            pending
        });
        if let Some(asker) = held {
            // Before the ended prompt's `Done`, so its reader knows that the agent goes on.
            channel::answer(asker, Answer::Held);
        }
        let Some(pending) = pending else {
            self.log.warn(
                Component::Acp,
                format!("response for unknown request id {id}"),
            );
            return;
        };
        let result = match RpcError::of(message) {
            Some(error) => Err(error),
            None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        match pending {
            Pending::Call(Call { method, tx }) => {
                if let Err(e) = &result {
                    self.log
                        .warn(Component::Acp, format!("{method} failed: {e}"));
                }
                channel::answer(tx, result);
            }
            // Neither its notice came nor did the turn end: some other answer.
            Pending::Steer(steer) => channel::answer(steer.answer, Answer::Unconfirmed),
            Pending::Operation(Operation::Load { dropped, tx }) => {
                if dropped > 0 {
                    self.log.debug(
                        Component::Acp,
                        format!("dropped {dropped} replayed updates during session/load"),
                    );
                }
                channel::answer(tx, result.map(|_| dropped));
            }
            Pending::Operation(Operation::Prompt(Prompt { session_id, tx, .. })) => {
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
                channel::tell(&tx, TurnEvent::Done(outcome));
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
    ///
    /// Answered at once is a request outside a live prompt: no prompt in that session, one being
    /// cancelled, or the connection closing.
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
        let live = (state.live_prompt()).filter(|prompt| prompt.session_id == session);
        let Some(prompt) = live else {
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
        let tx = prompt.tx.clone();
        if let Some(asked) = params["toolCall"]["toolCallId"].as_str() {
            prompt.cards.asked.insert(asked.to_owned());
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
        if state.inbound.is_waiting(&wire_id) {
            // One answer cannot serve two requests, and the agent may wait for either: the id
            // is answered once, without granting, and the prompt that used it is stopped.
            let retired = state.cancel_prompt(&self.out);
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
            state.cancel_prompt(&self.out);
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
            channel::tell(&tx, TurnEvent::PermissionOverflow);
            refuse();
            let retired = state.cancel_prompt(&self.out);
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
        state.inbound.insert(request.clone());
        channel::tell(&tx, TurnEvent::PermissionRequested(request));
    }

    /// Routes a `session/update`. While a `session/load` is in flight every one is replay and is
    /// dropped; an update for the prompt in flight goes to its stream; any other, and an unknown
    /// variant, goes to the log only.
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
        let text = params["update"]["content"]["text"].as_str();
        if kind == "agent_message_chunk"
            && text.is_some_and(|text| state.takes_notice(session_id, text))
        {
            return;
        }
        let mut prompt = match &mut state.operation {
            Some((_, Operation::Load { dropped, .. })) => {
                *dropped += 1;
                return;
            }
            Some((_, Operation::Prompt(prompt))) if prompt.session_id == session_id => Some(prompt),
            _ => None,
        };
        if let Some(Prompt { cards, .. }) = &mut prompt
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
            (Some(prompt), Some(event)) => {
                channel::tell(&prompt.tx, event);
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

#[cfg(test)]
pub(crate) mod tests;
