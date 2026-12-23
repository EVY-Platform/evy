//! Scriptable ACP v1 agent on stdio for tests.
//!
//! The agent uses the v1 types in `agent-client-protocol-schema` to parse requests and build
//! responses. A client that sends a malformed request gets an "invalid params" error here.
//!
//! Its defaults, environment variable names, exit codes and keywords are test data in
//! `config/fixtures/host/fake.json` (`evy_host::runtime::fake::FAKE`), and so are most scripted
//! replies; the values quoted here are the ones shipped there. The flags are documented on `Args`.
//!
//! While `<state-dir>/sessions.hold` exists, `session/new` is left unanswered
//! (`FakeAdapter::hold_sessions`).
//!
//! While `<state-dir>/turns.hold` exists, every prompt streams its reply and then stays open
//! until the file is removed or the prompt is cancelled (`FakeAdapter::hold_turns`).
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
//! | `recall <key>` | `Your <key> is <value>.` from the latest user message containing `<key> is <value>`, or the latest reply when no user message does (so "my code is ZX-4471" → "ZX-4471"), else `I don't know your <key>.` |
//! | `slow` | streams `tick N ` chunks until cancelled |
//! | `crash` | streams `about to crash`, then exits with code 3 without answering |
//! | `fail` | answers the prompt with a JSON-RPC error ("scripted failure") |
//! | `unknown-update` | echo, with a `sessionUpdate: "_evy_mystery"` update in the middle |
//! | `permission` / `permission-str` | sends `session/request_permission` (numeric / string id) for a command, waits, replies `permission outcome: <outcome>; responses: <n>`, where `<outcome>` is `cancelled` or `selected <option id>` and `<n>` counts every response that arrived for that request id; before the reply it sends a `completed` `tool_call_update` for the request's own tool call (the closing card) |
//! | `permission-two` | two requests at once (two ids, two tool calls), waits for both, replies both reports joined by ` \| ` |
//! | `permission-withdraw` | one request, then finishes the prompt without waiting for the answer |
//! | `permission-empty-option` / `permission-duplicate-option` | a request whose first option has an empty id / whose options share one id |
//! | `permission-clarify` | a question whose options are all answers (none refuses), then waits and closes the card |
//! | `permission-card` | one request, a `tool_call_update` for the request's own tool call (the card), a `tool_call` start with that same id and its progress, a `tool_call` for another tool that runs meanwhile; waits, then completes both |
//! | `checked-call` | checks the runtime's call of `hook.calls`; an allowed call starts, completes and is reported; replies `checked: <decision>` |
//! | `checked-question-other` | checks the runtime's command of `hook.commands`; once allowed, asks its own permission question showing `permission.command` instead, then reports the call; replies with the question's outcome as `permission` does |
//! | `unchecked-call` | a tool call that starts and completes with no check, then echoes |
//! | `hook-steps <step>…` | the hook steps of `hook.steps` for the runtime's call, in order (`FakeSteps` says what each does); replies with the answers to the questions it asked, or echoes when it asked none |
//! | `unchecked-open` | a tool call with an empty id that starts and never ends, with no check, then echoes |
//! | `noise` | writes a non-JSON line to stdout, then echoes |
//! | `trailing` | echoes, then sends one more `agent_message_chunk` ("late") after the response |
//! | anything else | `echo: <prompt>` |
//!
//! Every answered permission request is also reported on stderr (`permission_report`), so a
//! test can read the outcome and the response count of a prompt that was cancelled meanwhile.

#![expect(
    clippy::unwrap_used,
    reason = "test agent binary: a failure should crash the test"
)]

mod hook;
mod permission;
mod wire;

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, ContentBlock,
    Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, SessionCapabilities,
    SessionCloseCapabilities, SessionInfo, SessionListCapabilities, SessionUpdate, StopReason,
    UsageUpdate,
};
use clap::Parser;
use evy_host::contracts::{ACP, RPC, fill};
use evy_host::runtime::fake::{
    FAKE, FakeOpen, opens_path, prompted_path, reply_release_path, session_hold_path,
    turn_hold_path,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;

use crate::hook::Hook;
use crate::permission::Questions;
use crate::wire::{RpcResult, notify_update, respond, send, text_chunk, to_value};

#[derive(Debug, Parser)]
#[command(
    name = FAKE.agent.name.as_str(),
    about = "Scriptable ACP v1 agent for EVY tests"
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per command-line switch"
)]
struct Args {
    /// Directory holding `<session_id>.json` session files, in the format documented in
    /// `evy_host::runtime::fake`. One is written after every completed turn, and `session/load`
    /// reads it every time, so a file dropped in is loadable while the agent runs. The agent also
    /// writes its pid to `agent.pid` there.
    #[arg(long, env = FAKE.agent.env.state_dir.as_str())]
    state_dir: PathBuf,
    /// `agentInfo.name` reported in `initialize`.
    #[arg(long, env = FAKE.agent.env.name.as_str(), default_value = FAKE.agent.name.as_str())]
    name: String,
    /// Delay between streamed chunks.
    #[arg(long, env = FAKE.agent.env.chunk_delay_ms.as_str(), default_value_t = FAKE.agent.chunk_delay_ms)]
    chunk_delay_ms: u64,
    /// Do not advertise `sessionCapabilities.close`, and answer `session/close` with "method not
    /// found".
    #[arg(long, env = FAKE.agent.env.no_close.as_str())]
    no_close: bool,
    /// Keep running after stdin closes (to test kill paths).
    #[arg(long, env = FAKE.agent.env.ignore_eof.as_str())]
    ignore_eof: bool,
    /// After `session/cancel`, finish the prompt with `end_turn`. Tests only.
    #[arg(long)]
    end_turn_after_cancel: bool,
    /// A fixed reply whose normal end waits for the test.
    #[arg(long)]
    held_reply: Option<String>,
    /// Create and load sessions without attaching them.
    #[arg(long)]
    no_attach: bool,
    #[command(flatten)]
    hook: Hook,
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
    questions: Questions,
}

/// One prompt being answered.
struct Turn {
    /// The request's id.
    id: Value,
    session_id: String,
    text: String,
    cancel: Arc<AtomicBool>,
}

impl Turn {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn answer(&self, result: RpcResult) {
        respond(&self.id, result);
    }

    fn answer_cancelled(&self) {
        self.answer(Ok(to_value(&PromptResponse::new(StopReason::Cancelled))));
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Err(e) = std::fs::create_dir_all(&args.state_dir) {
        eprintln!("evy-fake-agent: cannot create state dir: {e}");
        std::process::exit(FAKE.agent.exit_codes.state_dir);
    }
    let _ = std::fs::write(
        args.state_dir.join(&FAKE.session_files.pid_file),
        std::process::id().to_string(),
    );
    eprintln!("evy-fake-agent ready (name {})", args.name);
    let ignore_eof = args.ignore_eof;
    let agent = Arc::new(Agent {
        args,
        sessions: Mutex::new(HashMap::new()),
        questions: Questions::new(),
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
            tokio::time::sleep(Duration::from_millis(FAKE.agent.idle_after_eof_ms)).await;
        }
    }
}

fn parse<T: DeserializeOwned>(message: &Value) -> Result<T, (i64, String)> {
    serde_json::from_value(message.get("params").cloned().unwrap_or(Value::Null))
        .map_err(|e| (RPC.codes.invalid_params, format!("Invalid params: {e}")))
}

fn word_chunks(text: &str) -> Vec<&str> {
    text.split_inclusive(' ').collect()
}

fn tokens(text: &str) -> usize {
    let usage = &FAKE.agent.usage;
    text.len() / usage.chars_per_token + usage.per_message
}

impl Agent {
    fn delay(&self) -> Duration {
        Duration::from_millis(self.args.chunk_delay_ms)
    }

    fn session_path(&self, id: &str) -> PathBuf {
        self.args
            .state_dir
            .join(format!("{id}.{}", FAKE.session_files.extension))
    }

    async fn handle(self: Arc<Self>, message: Value) {
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        match (method, id) {
            (None, Some(id)) => self.questions.answered(&id, message),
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
                match self.begin_prompt(&id, &message) {
                    Ok(turn) => {
                        let prompted = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(prompted_path(&self.args.state_dir));
                        if let Err(e) = prompted.and_then(|mut file| {
                            std::io::Write::write_all(
                                &mut file,
                                format!("{}\n", turn.session_id).as_bytes(),
                            )
                        }) {
                            eprintln!("evy-fake-agent: recording the prompt: {e}");
                        }
                        tokio::spawn(self.clone().run_prompt(turn));
                    }
                    Err(e) => respond(&id, Err(e)),
                }
            }
            (Some(method), Some(id)) => respond(&id, self.request(method, &message).await),
            (None, None) => eprintln!("evy-fake-agent: ignoring message {message}"),
        }
    }

    /// Answers any request but `session/prompt`.
    async fn request(&self, method: &str, message: &Value) -> RpcResult {
        let m = &ACP.methods;
        if method == m.initialize {
            self.initialize(message)
        } else if method == m.session_new {
            // Held by the test (`FakeAdapter::hold_sessions`).
            let hold = session_hold_path(&self.args.state_dir);
            while hold.exists() {
                tokio::time::sleep(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms)).await;
            }
            let scripted = self.next_open();
            if let Some(refusal) = self.refused(scripted) {
                Err(refusal)
            } else {
                match self.new_session(message) {
                    Ok(created) => {
                        let id = created["sessionId"].as_str().unwrap_or_default();
                        self.attach(id).await;
                        self.opened(scripted, created)
                    }
                    Err(e) => Err(e),
                }
            }
        } else if method == m.session_load {
            let scripted = self.next_open();
            if let Some(refusal) = self.refused(scripted) {
                Err(refusal)
            } else {
                let loaded = self.load_session(message).await;
                if loaded.is_ok()
                    && let Ok(request) = parse::<LoadSessionRequest>(message)
                {
                    self.attach(&request.session_id.0).await;
                }
                loaded.and_then(|loaded| self.opened(scripted, loaded))
            }
        } else if method == m.session_list {
            self.list_sessions(message)
        } else if method == m.session_close && !self.args.no_close {
            self.close_session(message)
        } else {
            Err((
                RPC.codes.method_not_found,
                format!("Method not found: {method}"),
            ))
        }
    }

    /// How the test scripted this open to end (`FakeAdapter::script_opens`), taken off the
    /// script.
    fn next_open(&self) -> Option<FakeOpen> {
        let path = opens_path(&self.args.state_dir);
        let mut opens: Vec<FakeOpen> = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
        let next = (!opens.is_empty()).then(|| opens.remove(0));
        if let Err(e) = std::fs::write(&path, serde_json::to_vec(&opens).unwrap_or_default()) {
            eprintln!("evy-fake-agent: updating the open script: {e}");
        }
        next
    }

    /// The error an open scripted to end before its hook attaches answers with.
    fn refused(&self, scripted: Option<FakeOpen>) -> Option<(i64, String)> {
        match scripted? {
            FakeOpen::Die => Some((
                RPC.codes.internal_error,
                "the session's process exited".to_owned(),
            )),
            FakeOpen::Refuse => Some((
                RPC.codes.invalid_params,
                "the session is unknown".to_owned(),
            )),
            FakeOpen::Fail => None,
        }
    }

    /// What an open answers once the session exists and its hook had its chance to attach.
    fn opened(&self, scripted: Option<FakeOpen>, result: Value) -> RpcResult {
        if scripted == Some(FakeOpen::Fail) {
            return Err((
                RPC.codes.internal_error,
                "the session failed after it opened".to_owned(),
            ));
        }
        Ok(result)
    }

    async fn attach(&self, session_id: &str) {
        if !self.args.no_attach {
            self.args.hook.attach(session_id).await;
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
        let uuid = uuid::Uuid::now_v7().to_string();
        let id = fill(&FAKE.agent.session_id, &[("uuid", &uuid)]);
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
            if m.role == FAKE.session_files.user_role {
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
            if path.extension().and_then(|e| e.to_str()) != Some(&FAKE.session_files.extension) {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let cwd = open
                .get(id)
                .map_or_else(|| self.args.state_dir.clone(), |s| s.cwd.clone());
            sessions.push(SessionInfo::new(id.to_owned(), cwd));
        }
        Ok(to_value(&ListSessionsResponse::new(sessions)))
    }

    fn close_session(&self, message: &Value) -> RpcResult {
        let request: CloseSessionRequest = parse(message)?;
        self.sessions.lock().unwrap().remove(&*request.session_id.0);
        Ok(to_value(&CloseSessionResponse::new()))
    }

    fn begin_prompt(&self, id: &Value, message: &Value) -> Result<Turn, (i64, String)> {
        let request: PromptRequest = parse(message)?;
        let session_id = request.session_id.0.to_string();
        let text: String = request
            .prompt
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(&session_id).ok_or((
            RPC.codes.resource_not_found,
            format!("Session {session_id} not found (create or load it first)"),
        ))?;
        session.cancel.store(false, Ordering::SeqCst);
        Ok(Turn {
            id: id.clone(),
            session_id,
            text,
            cancel: session.cancel.clone(),
        })
    }

    async fn run_prompt(self: Arc<Self>, turn: Turn) {
        if self.args.end_turn_after_cancel {
            self.end_turn_after_cancel(&turn).await;
            return;
        }

        let trimmed = turn.text.trim();
        let mut words = trimmed.split_whitespace();
        let keyword = words.next().unwrap_or_default().to_ascii_lowercase();
        let rest: Vec<&str> = words.collect();

        let Some(reply) = self.scripted_reply(&turn, &keyword, &rest).await else {
            return;
        };
        if !self.stream_reply(&turn, &keyword, &reply).await {
            return turn.answer_cancelled();
        }
        let used = match self.record_turn(&turn, &reply) {
            Ok(used) => used,
            Err(e) => return turn.answer(Err(e)),
        };
        notify_update(
            &turn.session_id,
            SessionUpdate::UsageUpdate(UsageUpdate::new(used, FAKE.agent.context_tokens)),
        );
        if self.args.held_reply.is_some() && !self.await_release(&turn).await {
            return turn.answer_cancelled();
        }

        let mut result = to_value(&PromptResponse::new(StopReason::EndTurn));
        // Extra field, as Hermes sends.
        result["usage"] = json!({"inputTokens": used, "outputTokens": tokens(&reply), "totalTokens": used + FAKE.agent.usage.total_extra});
        turn.answer(Ok(result));

        if keyword == FAKE.keywords.trailing {
            notify_update(
                &turn.session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(&FAKE.replies.late)),
            );
        }
    }

    /// Runs what `keyword` selects and returns the reply to stream. `None` when the turn is
    /// already answered.
    async fn scripted_reply(&self, turn: &Turn, keyword: &str, rest: &[&str]) -> Option<String> {
        let session_id = turn.session_id.as_str();
        let trimmed = turn.text.trim();
        let (keywords, replies) = (&FAKE.keywords, &FAKE.replies);
        let reply = if let Some(reply) = &self.args.held_reply {
            reply.clone()
        } else if keyword == keywords.slow {
            let mut i = 1u64;
            let pause = self
                .delay()
                .max(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms));
            while !turn.cancelled() {
                let tick = fill(&replies.tick, &[("n", &i.to_string())]);
                notify_update(
                    session_id,
                    SessionUpdate::AgentMessageChunk(text_chunk(&tick)),
                );
                i += 1;
                tokio::time::sleep(pause).await;
            }
            turn.answer_cancelled();
            return None;
        } else if keyword == keywords.crash {
            notify_update(
                session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(&replies.crash)),
            );
            eprintln!("evy-fake-agent: crashing on purpose");
            std::process::exit(FAKE.agent.exit_codes.crash);
        } else if keyword == keywords.fail {
            turn.answer(Err((RPC.codes.internal_error, replies.failure.clone())));
            return None;
        } else if keyword == keywords.noise {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", replies.noise);
            let _ = out.flush();
            replies.echo(trimmed)
        } else if let Some(reply) = self.questions.scenario(keyword, session_id).await {
            reply
        } else if keyword == keywords.checked_call {
            self.args.hook.checked_call(session_id).await
        } else if keyword == keywords.checked_question_other {
            self.args
                .hook
                .checked_question_other(session_id, &self.questions)
                .await
        } else if keyword == keywords.unchecked_call || keyword == keywords.unchecked_open {
            Hook::unchecked_call(session_id, keyword == keywords.unchecked_open);
            replies.echo(trimmed)
        } else if keyword == keywords.hook_steps {
            let answers = self
                .args
                .hook
                .steps(
                    session_id,
                    rest,
                    &turn.cancel,
                    self.delay(),
                    &self.questions,
                )
                .await;
            if answers.is_empty() {
                replies.echo(trimmed)
            } else {
                answers.join("\n")
            }
        } else if keyword == keywords.recall {
            let key = rest.join(" ");
            self.recall(session_id, &key)
        } else {
            replies.echo(trimmed)
        };
        Some(reply)
    }

    /// Streams `reply` in words, then holds the turn open while the test asks for it. False if it
    /// was cancelled.
    async fn stream_reply(&self, turn: &Turn, keyword: &str, reply: &str) -> bool {
        let session_id = turn.session_id.as_str();
        notify_update(
            session_id,
            SessionUpdate::AgentThoughtChunk(text_chunk(&FAKE.replies.thought)),
        );
        let chunks = word_chunks(reply);
        let mid = chunks.len() / 2;
        for (i, chunk) in chunks.iter().enumerate() {
            if turn.cancelled() {
                return false;
            }
            if i == mid && keyword == FAKE.keywords.unknown_update {
                let unknown = &FAKE.unknown;
                send(&json!({
                    "jsonrpc": RPC.jsonrpc,
                    "method": ACP.methods.session_update,
                    "params": {"sessionId": session_id, "update": {"sessionUpdate": unknown.update, "detail": unknown.update_detail}},
                }));
            }
            notify_update(
                session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(chunk)),
            );
            tokio::time::sleep(self.delay()).await;
        }
        // Held by the test (`FakeAdapter::hold_turns`): the reply has streamed, its end waits.
        let hold = turn_hold_path(&self.args.state_dir);
        while !turn.cancelled() && hold.exists() {
            tokio::time::sleep(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms)).await;
        }
        !turn.cancelled()
    }

    /// Saves the finished turn in its session. Returns the tokens the session now uses.
    fn record_turn(&self, turn: &Turn, reply: &str) -> Result<u64, (i64, String)> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions.get_mut(&turn.session_id).ok_or((
            RPC.codes.internal_error,
            "session closed during the turn".to_owned(),
        ))?;
        session.messages.push(Message {
            role: FAKE.session_files.user_role.clone(),
            text: turn.text.clone(),
        });
        session.messages.push(Message {
            role: FAKE.session_files.assistant_role.clone(),
            text: reply.to_owned(),
        });
        let used: usize = session.messages.iter().map(|m| tokens(&m.text)).sum();
        let snapshot = session.messages.clone();
        drop(sessions);
        self.persist(&turn.session_id, &snapshot)
            .map_err(|(_, e)| (RPC.codes.internal_error, e))?;
        Ok(used as u64)
    }

    /// Waits until the test releases the held reply. False if the turn was cancelled first.
    async fn await_release(&self, turn: &Turn) -> bool {
        let release = reply_release_path(&self.args.state_dir, &turn.session_id);
        let delay = Duration::from_millis(FAKE.agent.minimum_slow_delay_ms);
        loop {
            if turn.cancelled() {
                return false;
            }
            if std::fs::remove_file(&release).is_ok() {
                return true;
            }
            tokio::time::sleep(delay).await;
        }
    }

    /// One chunk so the turn is streaming, then a normal `end_turn` once cancel arrives.
    async fn end_turn_after_cancel(&self, turn: &Turn) {
        notify_update(
            &turn.session_id,
            SessionUpdate::AgentMessageChunk(text_chunk(&FAKE.replies.thought)),
        );
        let pause = self
            .delay()
            .max(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms));
        while !turn.cancelled() {
            tokio::time::sleep(pause).await;
        }
        turn.answer(Ok(to_value(&PromptResponse::new(StopReason::EndTurn))));
    }

    fn recall(&self, session_id: &str, key: &str) -> String {
        let replies = &FAKE.replies;
        if key.is_empty() {
            return replies.recall_empty.clone();
        }
        let sessions = self.sessions.lock().unwrap();
        let messages = sessions
            .get(session_id)
            .map_or_default(|s| s.messages.as_slice());
        let needle = fill(&replies.recall_needle, &[("key", &key.to_lowercase())]);
        let user = &FAKE.session_files.user_role;
        let trim: Vec<char> = replies.recall_trim.chars().collect();
        let found = messages
            .iter()
            .rev()
            .filter(|m| &m.role == user)
            .chain(messages.iter().rev().filter(|m| &m.role != user))
            .find_map(|m| {
                let lower = m.text.to_lowercase();
                let at = lower.find(&needle)?;
                // `to_lowercase` keeps ASCII byte offsets; fall back if the text is not ASCII.
                let after = m.text.get(at + needle.len()..)?;
                let value = after
                    .split_whitespace()
                    .next()?
                    .trim_end_matches(trim.as_slice());
                (!value.is_empty()).then(|| value.to_owned())
            });
        match found {
            Some(value) => replies.recall_found(key, &value),
            None => replies.recall_missing(key),
        }
    }

    fn persist(&self, id: &str, messages: &[Message]) -> Result<(), (i64, String)> {
        let path = self.session_path(id);
        let tmp = path.with_extension(&FAKE.session_files.temp_extension);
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
