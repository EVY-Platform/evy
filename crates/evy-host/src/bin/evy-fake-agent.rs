//! Scriptable ACP v1 agent on stdio for tests.
//!
//! Requests are parsed with the `agent-client-protocol` v1 schema types and answers are built from
//! them, so a client that sends a malformed request gets an "invalid params" error here.
//!
//! # Flags (each also as an env var)
//!
//! - `--state-dir <dir>` (`EVY_FAKE_STATE_DIR`): sessions persist as `<dir>/<session_id>.json` in
//!   the format documented in `evy_host::runtime::fake`
//!   (`{"messages":[{"role":"user"|"assistant","text":"…"}]}`), written after every completed
//!   turn (temp file + rename). `session/load` reads the file every time, so a file dropped into
//!   the dir by the fake adapter is loadable (that is how it imports), also while the agent runs.
//!   The agent also writes its pid to `<dir>/agent.pid`.
//! - `--name <agentInfo name>` (`EVY_FAKE_NAME`), `--chunk-delay-ms <ms>`
//!   (`EVY_FAKE_CHUNK_DELAY_MS`, default 5).
//! - `--no-close` (`EVY_FAKE_NO_CLOSE`): do not advertise `sessionCapabilities.close` (and answer
//!   `session/close` with "method not found").
//! - `--ignore-eof` (`EVY_FAKE_IGNORE_EOF`): keep running after stdin closes (to test kill paths).
//!
//! Capabilities: `loadSession: true`, `sessionCapabilities: {list, close}`.
//!
//! # Behaviour
//!
//! - `session/new` creates `<id>.json` (no messages) and returns a fresh `fake-<uuid>` id.
//! - `session/load` replays the history as `user_message_chunk` / `agent_message_chunk` updates
//!   (assistant text word by word) before it answers; an unknown id is error -32002.
//! - `session/prompt` needs the session to be created or loaded in this process (like a real
//!   agent). Every successful turn streams `agent_thought_chunk`, the reply as several
//!   `agent_message_chunk`s, then a `usage_update`, and answers with an extra `usage` field next
//!   to `stopReason` (as Hermes does). A `session/cancel` between chunks ends the turn with
//!   `cancelled`; cancelled and failed turns are not persisted.
//! - `session/list` lists every `*.json` session file; `session/close` forgets the session until
//!   it is loaded again.
//!
//! # Prompt keywords (the first word of the prompt)
//!
//! | Prompt | Reply |
//! | --- | --- |
//! | `recall <key>` | `Your <key> is <value>.` from the latest history message containing `<key> is <value>` (so "my code is ZX-4471" → "ZX-4471"), else `I don't know your <key>.` |
//! | `slow` | streams `tick N ` chunks until cancelled |
//! | `crash` | streams `about to crash`, then exits with code 3 without answering |
//! | `fail` | answers the prompt with a JSON-RPC error ("scripted failure") |
//! | `unknown-update` | echo, with a `sessionUpdate: "_evy_mystery"` update in the middle |
//! | `unknown-stop` | echo chunks, then `stopReason: "_evy_mystery_stop"` |
//! | `permission` / `permission-str` | sends `session/request_permission` (numeric / string id), waits, replies `permission outcome: <outcome>` |
//! | `noise` | writes a non-JSON line to stdout, then echoes |
//! | `trailing` | echoes, then sends one more `agent_message_chunk` ("late") after the response |
//! | anything else | `echo: <prompt>` |

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, ContentBlock,
    ContentChunk, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse,
    RequestPermissionRequest, SessionCapabilities, SessionCloseCapabilities, SessionInfo,
    SessionListCapabilities, SessionNotification, SessionUpdate, StopReason, TextContent,
    ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use clap::Parser;
use evy_host::contracts::{ACP, RPC};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::oneshot;

#[derive(Debug, Parser)]
#[command(
    name = "evy-fake-agent",
    about = "Scriptable ACP v1 agent for EVY tests"
)]
struct Args {
    /// Directory holding `<session_id>.json` session files.
    #[arg(long, env = "EVY_FAKE_STATE_DIR")]
    state_dir: PathBuf,
    /// `agentInfo.name` reported in `initialize`.
    #[arg(long, env = "EVY_FAKE_NAME", default_value = "evy-fake-agent")]
    name: String,
    /// Delay between streamed chunks.
    #[arg(long, env = "EVY_FAKE_CHUNK_DELAY_MS", default_value_t = 5)]
    chunk_delay_ms: u64,
    /// Do not advertise `sessionCapabilities.close`.
    #[arg(long, env = "EVY_FAKE_NO_CLOSE")]
    no_close: bool,
    /// Keep running after stdin closes.
    #[arg(long, env = "EVY_FAKE_IGNORE_EOF")]
    ignore_eof: bool,
}

/// The session file format shared with `evy_host::runtime::fake`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SessionFile {
    messages: Vec<Message>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Message {
    role: String,
    text: String,
}

struct Session {
    cwd: PathBuf,
    messages: Vec<Message>,
    cancel: Arc<AtomicBool>,
}

struct Agent {
    args: Args,
    sessions: Mutex<HashMap<String, Session>>,
    /// Our requests to the client (permission asks), by id as JSON text.
    waiting: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    next_request: AtomicU64,
}

type RpcResult = Result<Value, (i64, String)>;

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Err(e) = std::fs::create_dir_all(&args.state_dir) {
        eprintln!("evy-fake-agent: cannot create state dir: {e}");
        std::process::exit(2);
    }
    let _ = std::fs::write(
        args.state_dir.join("agent.pid"),
        std::process::id().to_string(),
    );
    eprintln!("evy-fake-agent ready (name {})", args.name);
    let ignore_eof = args.ignore_eof;
    let agent = Arc::new(Agent {
        args,
        sessions: Mutex::new(HashMap::new()),
        waiting: Mutex::new(HashMap::new()),
        next_request: AtomicU64::new(1),
    });

    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(message) => agent.clone().handle(message).await,
            Err(e) => eprintln!("evy-fake-agent: ignoring non-JSON input ({e}): {line}"),
        }
    }
    eprintln!("evy-fake-agent: stdin closed");
    if ignore_eof {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }
}

/// Writes one JSON-RPC message as a line (flushed, so it survives an immediate exit).
fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn respond(id: &Value, result: RpcResult) {
    match result {
        Ok(result) => send(&json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})),
        Err((code, message)) => send(&json!({
            "jsonrpc": RPC.jsonrpc, "id": id, "error": {"code": code, "message": message},
        })),
    }
}

fn notify_update(session_id: &str, update: SessionUpdate) {
    let params = SessionNotification::new(session_id.to_owned(), update);
    send(
        &json!({"jsonrpc": RPC.jsonrpc, "method": ACP.methods.session_update, "params": to_value(&params)}),
    );
}

fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
}

fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("schema types serialize")
}

fn parse<T: DeserializeOwned>(message: &Value) -> Result<T, (i64, String)> {
    serde_json::from_value(message.get("params").cloned().unwrap_or(Value::Null))
        .map_err(|e| (RPC.codes.invalid_params, format!("Invalid params: {e}")))
}

/// Splits text into word chunks that concatenate back to the text.
fn word_chunks(text: &str) -> Vec<&str> {
    text.split_inclusive(' ').collect()
}

impl Agent {
    fn delay(&self) -> Duration {
        Duration::from_millis(self.args.chunk_delay_ms)
    }

    fn session_path(&self, id: &str) -> PathBuf {
        self.args.state_dir.join(format!("{id}.json"))
    }

    async fn handle(self: Arc<Self>, message: Value) {
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        match (method, id) {
            (None, Some(id)) => {
                // A response to one of our requests.
                if let Some(tx) = self.waiting.lock().unwrap().remove(&id.to_string()) {
                    let _ = tx.send(message);
                }
            }
            (Some(method), None) if method == ACP.methods.session_cancel => {
                match parse::<CancelNotification>(&message) {
                    Ok(n) => {
                        if let Some(s) = self.sessions.lock().unwrap().get(&*n.session_id.0) {
                            s.cancel.store(true, Ordering::SeqCst);
                        }
                    }
                    Err((_, e)) => eprintln!("evy-fake-agent: bad session/cancel: {e}"),
                }
            }
            (Some(method), None) => eprintln!("evy-fake-agent: ignoring notification {method}"),
            (Some(method), Some(id)) if method == ACP.methods.session_prompt => {
                // Set up synchronously so a cancel on the next line is never lost, then stream
                // in a task so cancels can be read meanwhile.
                match self.begin_prompt(&message) {
                    Ok((session_id, text, cancel)) => {
                        tokio::spawn(self.clone().run_prompt(id, session_id, text, cancel));
                    }
                    Err(e) => respond(&id, Err(e)),
                }
            }
            (Some(method), Some(id)) => {
                let m = &ACP.methods;
                let result = if method == m.initialize {
                    self.initialize(&message)
                } else if method == m.session_new {
                    self.new_session(&message)
                } else if method == m.session_load {
                    self.load_session(&message).await
                } else if method == m.session_list {
                    self.list_sessions(&message)
                } else if method == m.session_close && !self.args.no_close {
                    self.close_session(&message)
                } else {
                    Err((
                        RPC.codes.method_not_found,
                        format!("Method not found: {method}"),
                    ))
                };
                respond(&id, result);
            }
            (None, None) => eprintln!("evy-fake-agent: ignoring message {message}"),
        }
    }

    fn initialize(&self, message: &Value) -> RpcResult {
        let request: InitializeRequest = parse(message)?;
        eprintln!(
            "evy-fake-agent: initialize from {:?}",
            request.client_info.map(|i| i.name)
        );
        let mut sessions = SessionCapabilities::new().list(SessionListCapabilities::new());
        if !self.args.no_close {
            sessions = sessions.close(SessionCloseCapabilities::new());
        }
        let response = InitializeResponse::new(ProtocolVersion::from(ACP.protocol_version))
            .agent_capabilities(
                AgentCapabilities::new()
                    .load_session(true)
                    .session_capabilities(sessions),
            )
            .agent_info(Implementation::new(
                self.args.name.clone(),
                env!("CARGO_PKG_VERSION"),
            ));
        Ok(to_value(&response))
    }

    fn new_session(&self, message: &Value) -> RpcResult {
        let request: NewSessionRequest = parse(message)?;
        let id = format!("fake-{}", uuid::Uuid::now_v7());
        self.persist(&id, &[])?;
        self.sessions.lock().unwrap().insert(
            id.clone(),
            Session {
                cwd: request.cwd,
                messages: Vec::new(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(to_value(&NewSessionResponse::new(id)))
    }

    async fn load_session(&self, message: &Value) -> RpcResult {
        let request: LoadSessionRequest = parse(message)?;
        let id = request.session_id.0.to_string();
        let file = read_session(&self.session_path(&id)).map_err(|e| {
            (
                RPC.codes.resource_not_found,
                format!("Session {id} not found: {e}"),
            )
        })?;
        for m in &file.messages {
            if m.role == "user" {
                notify_update(&id, SessionUpdate::UserMessageChunk(text_chunk(&m.text)));
            } else {
                for chunk in word_chunks(&m.text) {
                    notify_update(&id, SessionUpdate::AgentMessageChunk(text_chunk(chunk)));
                }
            }
            tokio::time::sleep(self.delay()).await;
        }
        self.sessions.lock().unwrap().insert(
            id,
            Session {
                cwd: request.cwd,
                messages: file.messages,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(to_value(&LoadSessionResponse::new()))
    }

    fn list_sessions(&self, message: &Value) -> RpcResult {
        let _request: ListSessionsRequest = parse(message)?;
        let entries = std::fs::read_dir(&self.args.state_dir).map_err(|e| {
            (
                RPC.codes.internal_error,
                format!("cannot read state dir: {e}"),
            )
        })?;
        let open = self.sessions.lock().unwrap();
        let mut sessions = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let cwd = open
                .get(id)
                .map(|s| s.cwd.clone())
                .unwrap_or_else(|| self.args.state_dir.clone());
            sessions.push(SessionInfo::new(id.to_owned(), cwd));
        }
        Ok(to_value(&ListSessionsResponse::new(sessions)))
    }

    fn close_session(&self, message: &Value) -> RpcResult {
        let request: CloseSessionRequest = parse(message)?;
        self.sessions.lock().unwrap().remove(&*request.session_id.0);
        Ok(to_value(&CloseSessionResponse::new()))
    }

    fn begin_prompt(
        &self,
        message: &Value,
    ) -> Result<(String, String, Arc<AtomicBool>), (i64, String)> {
        let request: PromptRequest = parse(message)?;
        let id = request.session_id.0.to_string();
        let text: String = request
            .prompt
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(&id).ok_or((
            RPC.codes.resource_not_found,
            format!("Session {id} not found (create or load it first)"),
        ))?;
        session.cancel.store(false, Ordering::SeqCst);
        Ok((id, text, session.cancel.clone()))
    }

    async fn run_prompt(
        self: Arc<Self>,
        id: Value,
        session_id: String,
        text: String,
        cancel: Arc<AtomicBool>,
    ) {
        let trimmed = text.trim();
        let mut words = trimmed.split_whitespace();
        let keyword = words.next().unwrap_or_default().to_ascii_lowercase();
        let rest: Vec<&str> = words.collect();

        let reply = match keyword.as_str() {
            "slow" => {
                let mut i = 1u64;
                while !cancel.load(Ordering::SeqCst) {
                    notify_update(
                        &session_id,
                        SessionUpdate::AgentMessageChunk(text_chunk(&format!("tick {i} "))),
                    );
                    i += 1;
                    tokio::time::sleep(self.delay().max(Duration::from_millis(1))).await;
                }
                return respond(
                    &id,
                    Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
                );
            }
            "crash" => {
                notify_update(
                    &session_id,
                    SessionUpdate::AgentMessageChunk(text_chunk("about to crash")),
                );
                eprintln!("evy-fake-agent: crashing on purpose");
                std::process::exit(3);
            }
            "fail" => {
                return respond(
                    &id,
                    Err((RPC.codes.internal_error, "scripted failure".to_owned())),
                );
            }
            "noise" => {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "this line is not JSON-RPC");
                let _ = out.flush();
                format!("echo: {trimmed}")
            }
            "permission" | "permission-str" => {
                let outcome = self
                    .ask_permission(&session_id, keyword == "permission-str")
                    .await;
                format!("permission outcome: {outcome}")
            }
            "recall" => {
                let key = rest.join(" ");
                self.recall(&session_id, &key)
            }
            _ => format!("echo: {trimmed}"),
        };

        // Stream the reply: a thought, the reply word by word, then usage.
        notify_update(
            &session_id,
            SessionUpdate::AgentThoughtChunk(text_chunk("thinking")),
        );
        let chunks = word_chunks(&reply);
        let mid = chunks.len() / 2;
        for (i, chunk) in chunks.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return respond(
                    &id,
                    Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
                );
            }
            if i == mid && keyword == "unknown-update" {
                send(&json!({
                    "jsonrpc": RPC.jsonrpc,
                    "method": ACP.methods.session_update,
                    "params": {"sessionId": session_id, "update": {"sessionUpdate": "_evy_mystery", "detail": 1}},
                }));
            }
            notify_update(
                &session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(chunk)),
            );
            tokio::time::sleep(self.delay()).await;
        }
        if cancel.load(Ordering::SeqCst) {
            return respond(
                &id,
                Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
            );
        }

        let used = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get_mut(&session_id) {
                Some(session) => {
                    session.messages.push(Message {
                        role: "user".into(),
                        text: text.clone(),
                    });
                    session.messages.push(Message {
                        role: "assistant".into(),
                        text: reply.clone(),
                    });
                    let used: usize = session.messages.iter().map(|m| m.text.len() / 4 + 1).sum();
                    let snapshot = session.messages.clone();
                    drop(sessions);
                    if let Err((_, e)) = self.persist(&session_id, &snapshot) {
                        return respond(&id, Err((RPC.codes.internal_error, e)));
                    }
                    used as u64
                }
                None => {
                    return respond(
                        &id,
                        Err((
                            RPC.codes.internal_error,
                            "session closed during the turn".into(),
                        )),
                    );
                }
            }
        };
        notify_update(
            &session_id,
            SessionUpdate::UsageUpdate(UsageUpdate::new(used, 65536)),
        );

        let mut result = if keyword == "unknown-stop" {
            json!({"stopReason": "_evy_mystery_stop"})
        } else {
            to_value(&PromptResponse::new(StopReason::EndTurn))
        };
        // Extra field, as Hermes sends.
        result["usage"] = json!({"inputTokens": used, "outputTokens": reply.len() / 4 + 1, "totalTokens": used + 1});
        respond(&id, Ok(result));

        if keyword == "trailing" {
            notify_update(
                &session_id,
                SessionUpdate::AgentMessageChunk(text_chunk("late")),
            );
        }
    }

    /// Asks the client for permission and returns the outcome it chose.
    async fn ask_permission(&self, session_id: &str, string_id: bool) -> String {
        let n = self.next_request.fetch_add(1, Ordering::SeqCst);
        let id = if string_id {
            json!(format!("perm-{n}"))
        } else {
            json!(1000 + n)
        };
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.to_string(), tx);
        let request = RequestPermissionRequest::new(
            session_id.to_owned(),
            ToolCallUpdate::new("call-1", ToolCallUpdateFields::new().title("Write a file")),
            vec![
                PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
            ],
        );
        send(&json!({
            "jsonrpc": RPC.jsonrpc,
            "id": id,
            "method": ACP.methods.request_permission,
            "params": to_value(&request),
        }));
        match rx.await {
            Ok(response) => response["result"]["outcome"]["outcome"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("unexpected answer {response}")),
            Err(_) => "no answer".to_owned(),
        }
    }

    /// `Your <key> is <value>.` from the newest message containing `<key> is <value>`.
    fn recall(&self, session_id: &str, key: &str) -> String {
        if key.is_empty() {
            return "What should I recall?".to_owned();
        }
        let sessions = self.sessions.lock().unwrap();
        let messages = sessions
            .get(session_id)
            .map(|s| s.messages.as_slice())
            .unwrap_or_default();
        let needle = format!("{} is ", key.to_lowercase());
        let found = messages
            .iter()
            .rev()
            .filter(|m| m.role == "user")
            .chain(messages.iter().rev().filter(|m| m.role != "user"))
            .find_map(|m| {
                let lower = m.text.to_lowercase();
                let at = lower.find(&needle)?;
                // `to_lowercase` keeps ASCII byte offsets; fall back if the text is not ASCII.
                let after = m.text.get(at + needle.len()..)?;
                let value = after
                    .split_whitespace()
                    .next()?
                    .trim_end_matches(['.', ',', '!', '?', ';', ':']);
                (!value.is_empty()).then(|| value.to_owned())
            });
        match found {
            Some(value) => format!("Your {key} is {value}."),
            None => format!("I don't know your {key}."),
        }
    }

    /// Writes `<id>.json` atomically (temp file + rename).
    fn persist(&self, id: &str, messages: &[Message]) -> Result<(), (i64, String)> {
        let path = self.session_path(id);
        let tmp = path.with_extension("json.tmp");
        let body = serde_json::to_vec(&SessionFile {
            messages: messages.to_vec(),
        })
        .map_err(|e| (RPC.codes.internal_error, e.to_string()))?;
        std::fs::write(&tmp, body)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| {
                (
                    RPC.codes.internal_error,
                    format!("cannot save session {id}: {e}"),
                )
            })
    }
}

fn read_session(path: &Path) -> Result<SessionFile, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid session file: {e}"))
}
