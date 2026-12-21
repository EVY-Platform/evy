//! Scriptable ACP v1 agent on stdio for tests.
//!
//! The agent uses the v1 types in `agent-client-protocol-schema` to parse requests and build
//! responses. A client that sends a malformed request gets an "invalid params" error here.
//!
//! Every default, environment variable name, exit code, keyword and scripted reply below is test
//! data in `config/fixtures/host/fake.json` (`evy_host::runtime::fake::FAKE`); the values quoted
//! here are the ones shipped there.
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
//! - `--runtime <pi|hermes>`: the runtime whose hook the agent stands in for, with the hook's
//!   route and token in `EVY_HOOK_URL` and `EVY_HOOK_TOKEN`. The agent then attaches every
//!   session it creates or loads before answering, as the runtimes' hooks do, unless
//!   `--no-attach`.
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
//! | `recall <key>` | `Your <key> is <value>.` from the latest history message containing `<key> is <value>` (so "my code is ZX-4471" → "ZX-4471"), else `I don't know your <key>.` |
//! | `slow` | streams `tick N ` chunks until cancelled |
//! | `crash` | streams `about to crash`, then exits with code 3 without answering |
//! | `fail` | answers the prompt with a JSON-RPC error ("scripted failure") |
//! | `unknown-update` | echo, with a `sessionUpdate: "_evy_mystery"` update in the middle |
//! | `unknown-stop` | echo chunks, then `stopReason: "_evy_mystery_stop"` |
//! | `permission` / `permission-str` | sends `session/request_permission` (numeric / string id) for a command, waits, replies `permission outcome: <outcome>; responses: <n>`, where `<outcome>` is `cancelled` or `selected <option id>` and `<n>` counts every response that arrived for that request id |
//! | `permission-two` | two requests at once (two ids, two tool calls), waits for both, replies both reports joined by ` \| ` |
//! | `permission-withdraw` | one request, then finishes the prompt without waiting for the answer |
//! | `permission-empty-option` / `permission-duplicate-option` | a request whose first option has an empty id / whose options share one id |
//! | `permission-replay` | the same request twice under one wire id, then waits |
//! | `permission-disconnect` | one request, then exits with code 3 |
//! | `permission-clarify` | a question whose options are all answers (none refuses), then waits |
//! | `permission-card` | one request, a `tool_call_update` for the request's own tool call (the card), a `tool_call` start with that same id, a `tool_call` for another tool that runs meanwhile; waits, then completes the other tool |
//! | `checked-call` | checks the runtime's call of `hook.calls`; an allowed call starts, completes and is reported; replies `checked: <decision>` |
//! | `checked-question` | checks the runtime's command of `hook.commands`; once allowed, asks its own permission question showing the command EVY sent, then reports it; replies with the question's outcome as `permission` does |
//! | `checked-question-other` | the same, with the question showing `permission.command` instead |
//! | `unchecked-call` | a tool call that starts and completes with no check, then echoes |
//! | `hook-steps <step>…` | the hook steps of `hook.steps` for the runtime's call, in order (check, start, complete, fail, report, wait for cancel), then echoes |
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

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, ContentBlock,
    ContentChunk, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse,
    RequestPermissionRequest, SessionCapabilities, SessionCloseCapabilities, SessionInfo,
    SessionListCapabilities, SessionNotification, SessionUpdate, StopReason, TextContent, ToolCall,
    ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind, UsageUpdate,
};
use clap::Parser;
use evy_host::contracts::{ACP, PREFLIGHT, RPC, fill};
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::fake::{
    FAKE, FakeOpen, opens_path, prompted_path, reply_release_path, session_hold_path,
    turn_hold_path,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::oneshot;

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
    /// Directory holding `<session_id>.json` session files.
    #[arg(long, env = FAKE.agent.env.state_dir.as_str())]
    state_dir: PathBuf,
    /// `agentInfo.name` reported in `initialize`.
    #[arg(long, env = FAKE.agent.env.name.as_str(), default_value = FAKE.agent.name.as_str())]
    name: String,
    /// Delay between streamed chunks.
    #[arg(long, env = FAKE.agent.env.chunk_delay_ms.as_str(), default_value_t = FAKE.agent.chunk_delay_ms)]
    chunk_delay_ms: u64,
    /// Do not advertise `sessionCapabilities.close`.
    #[arg(long, env = FAKE.agent.env.no_close.as_str())]
    no_close: bool,
    /// Keep running after stdin closes.
    #[arg(long, env = FAKE.agent.env.ignore_eof.as_str())]
    ignore_eof: bool,
    /// After `session/cancel`, finish the prompt with `end_turn`. Tests only.
    #[arg(long)]
    end_turn_after_cancel: bool,
    /// A fixed reply whose normal end waits for the test.
    #[arg(long)]
    held_reply: Option<String>,
    /// The runtime whose hook the agent stands in for.
    #[arg(long)]
    runtime: Option<RuntimeKind>,
    /// Create and load sessions without attaching them.
    #[arg(long)]
    no_attach: bool,
    #[arg(long, env = PREFLIGHT.environment.url.as_str())]
    hook_url: Option<String>,
    #[arg(long, env = PREFLIGHT.environment.token.as_str(), hide_env_values = true)]
    hook_token: Option<String>,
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
    /// Responses received per request id (as JSON text), also after the first one.
    responses: Mutex<HashMap<String, u64>>,
    next_request: AtomicU64,
}

struct Ask {
    id: Value,
    answer: oneshot::Receiver<Value>,
}

type RpcResult = Result<Value, (i64, String)>;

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
        waiting: Mutex::new(HashMap::new()),
        responses: Mutex::new(HashMap::new()),
        next_request: AtomicU64::new(FAKE.agent.first_request),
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

fn send_permission(id: &Value, request: &RequestPermissionRequest) {
    send(&json!({
        "jsonrpc": RPC.jsonrpc,
        "id": id,
        "method": ACP.methods.request_permission,
        "params": to_value(request),
    }));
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

fn word_chunks(text: &str) -> Vec<&str> {
    text.split_inclusive(' ').collect()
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
            (None, Some(id)) => {
                // A response to one of our requests; counted even if nobody waits for it.
                let key = id.to_string();
                *self
                    .responses
                    .lock()
                    .unwrap()
                    .entry(key.clone())
                    .or_default() += 1;
                if let Some(tx) = self.waiting.lock().unwrap().remove(&key) {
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
                        let prompted = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(prompted_path(&self.args.state_dir));
                        if let Err(e) = prompted.and_then(|mut file| {
                            std::io::Write::write_all(
                                &mut file,
                                format!("{session_id}\n").as_bytes(),
                            )
                        }) {
                            eprintln!("evy-fake-agent: recording the prompt: {e}");
                        }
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
                    // Held by the test (`FakeAdapter::hold_sessions`).
                    let hold = session_hold_path(&self.args.state_dir);
                    while hold.exists() {
                        tokio::time::sleep(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms))
                            .await;
                    }
                    let scripted = self.next_open();
                    if let Some(refusal) = self.refused(scripted) {
                        Err(refusal)
                    } else {
                        match self.new_session(&message) {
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
                        let loaded = self.load_session(&message).await;
                        if loaded.is_ok()
                            && let Ok(request) = parse::<LoadSessionRequest>(&message)
                        {
                            self.attach(&request.session_id.0).await;
                        }
                        loaded.and_then(|loaded| self.opened(scripted, loaded))
                    }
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

    /// One call to the hook route, as a runtime's hook makes it: the status and the answer.
    /// `None` without a runtime or a route.
    async fn hook(&self, verb: &str, mut body: Value) -> Option<(u16, Value)> {
        self.args.runtime?;
        let url = self.args.hook_url.as_ref().filter(|url| !url.is_empty())?;
        let token = self.args.hook_token.as_ref()?;
        body[&PREFLIGHT.envelope.version] = PREFLIGHT.version.into();
        body[&PREFLIGHT.envelope.verb] = verb.into();
        let response = reqwest::Client::new()
            .post(url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("{} {token}", PREFLIGHT.authorization_scheme),
            )
            .json(&body)
            .send()
            .await;
        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                Some((status, response.json().await.unwrap_or(Value::Null)))
            }
            Err(e) => {
                eprintln!("evy-fake-agent: the hook route did not answer: {e}");
                None
            }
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
        if self.args.no_attach {
            return;
        }
        let [attach, ..] = PREFLIGHT.verbs();
        if let Some((status, _)) = self.hook(attach, json!({"session_id": session_id})).await {
            eprintln!("evy-fake-agent: attached {session_id}: {status}");
        }
    }

    /// Checks the runtime's call; an allowed one starts, completes and is reported.
    async fn checked_call(&self, session_id: &str) -> String {
        let [_, check, report] = PREFLIGHT.verbs();
        let [completed, _] = PREFLIGHT.outcomes();
        let call = &FAKE.hook.calls[&self.args.runtime.expect("checked-call needs --runtime")];
        let asked = json!({
            "session_id": session_id,
            "tool_call_id": call.tool_call_id,
            "tool": call.tool,
            "arguments": call.arguments,
        });
        let answer = match self.hook(check, asked).await {
            Some((_, answer)) => answer,
            None => Value::Null,
        };
        let decision = answer["decision"].as_str().unwrap_or_default().to_owned();
        let Some(operation) = answer["operation"].as_str() else {
            return fill(&FAKE.replies.checked, &[("decision", &decision)]);
        };
        let mut arguments = call.arguments.clone();
        if let (Some(fields), Some(replaced)) =
            (arguments.as_object_mut(), answer["arguments"].as_object())
        {
            fields.extend(replaced.clone());
        }
        notify_update(
            session_id,
            SessionUpdate::ToolCall(
                ToolCall::new(call.tool_call_id.as_str(), call.tool.as_str())
                    .status(ToolCallStatus::InProgress)
                    .raw_input(arguments),
            ),
        );
        notify_update(
            session_id,
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                call.tool_call_id.as_str(),
                ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
            )),
        );
        let mut reported = json!({"operation": operation, "outcome": completed});
        if answer["result"].as_u64().is_some_and(|wanted| wanted > 0) {
            reported["result"] = FAKE.replies.hook_result.as_str().into();
        }
        let _ = self.hook(report, reported).await;
        fill(&FAKE.replies.checked, &[("decision", &decision)])
    }

    /// Checks the runtime's command; once allowed, asks a question about it as Hermes does for a
    /// command it finds dangerous (showing the command EVY sent, or `permission.command` when
    /// `other`), then reports the call.
    async fn checked_question(&self, session_id: &str, other: bool) -> String {
        let [_, check, report] = PREFLIGHT.verbs();
        let [completed, _] = PREFLIGHT.outcomes();
        let p = &FAKE.permission;
        let call =
            &FAKE.hook.commands[&self.args.runtime.expect("checked-question needs --runtime")];
        let asked = json!({
            "session_id": session_id,
            "tool_call_id": call.tool_call_id,
            "tool": call.tool,
            "arguments": call.arguments,
        });
        let answer = match self.hook(check, asked).await {
            Some((_, answer)) => answer,
            None => Value::Null,
        };
        let Some(operation) = answer["operation"].as_str() else {
            let decision = answer["decision"].as_str().unwrap_or_default();
            return fill(&FAKE.replies.checked, &[("decision", decision)]);
        };
        let sent = (answer["arguments"]["command"].as_str())
            .or_else(|| call.arguments["command"].as_str())
            .unwrap_or_default();
        let shown = if other { p.command.as_str() } else { sent };
        let reply = (self.command_question(session_id, &call.tool_call_id, shown)).await;
        let _ = (self.hook(
            report,
            json!({"operation": operation, "outcome": completed}),
        ))
        .await;
        reply
    }

    /// Runs the hook steps `words` names (`hook.steps`) for the runtime's call of `hook.calls`.
    /// Returns the answers to the questions it asked, in order.
    async fn hook_steps(
        &self,
        session_id: &str,
        words: &[&str],
        cancel: &AtomicBool,
    ) -> Vec<String> {
        let [_, check, report] = PREFLIGHT.verbs();
        let [completed, _] = PREFLIGHT.outcomes();
        let steps = &FAKE.hook.steps;
        let runtime = self.args.runtime.expect("hook-steps needs --runtime");
        let call = &FAKE.hook.calls[&runtime];
        let command = &FAKE.hook.commands[&runtime];
        let mut allowed = std::collections::VecDeque::new();
        let mut answers = Vec::new();
        // Each checked command gets its own id; the last one's is the one asked about or ended.
        let mut commands = 0;
        let mut sent = String::new();
        for word in words {
            let command_id = format!("{}-{commands}", command.tool_call_id);
            if *word == steps.check_command {
                commands += 1;
                let id = format!("{}-{commands}", command.tool_call_id);
                let asked = json!({
                    "session_id": session_id,
                    "tool_call_id": id,
                    "tool": command.tool,
                    "arguments": command.arguments,
                });
                if let Some((_, answer)) = self.hook(check, asked).await
                    && let Some(operation) = answer["operation"].as_str()
                {
                    allowed.push_back(operation.to_owned());
                    (answer["arguments"]["command"].as_str())
                        .unwrap_or_default()
                        .clone_into(&mut sent);
                    // Titled and described as Hermes does: a title of its own rendering of the
                    // command run, on one line, and the command run as text.
                    let rendered = sent.split_whitespace().collect::<Vec<_>>().join(" ");
                    notify_update(
                        session_id,
                        SessionUpdate::ToolCall(
                            ToolCall::new(id, format!("{}: {rendered}", command.tool))
                                .status(ToolCallStatus::InProgress)
                                .content(vec![ToolCallContent::from(format!("$ {sent}"))])
                                .raw_input(json!({
                                    "command": sent,
                                    &FAKE.hook.echo_field: sent,
                                })),
                        ),
                    );
                }
                continue;
            }
            if *word == steps.ask_command {
                answers.push(self.command_question(session_id, &command_id, &sent).await);
                continue;
            }
            if *word == steps.end_command {
                notify_update(
                    session_id,
                    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                        command_id.clone(),
                        ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
                    )),
                );
                continue;
            }
            let id = if *word == steps.check_empty || *word == steps.start_empty {
                ""
            } else {
                call.tool_call_id.as_str()
            };
            let update = |status| {
                notify_update(
                    session_id,
                    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                        id,
                        ToolCallUpdateFields::new().status(status),
                    )),
                );
            };
            if *word == steps.check || *word == steps.check_empty {
                let asked = json!({
                    "session_id": session_id,
                    "tool_call_id": id,
                    "tool": call.tool,
                    "arguments": call.arguments,
                });
                if let Some((_, answer)) = self.hook(check, asked).await
                    && let Some(operation) = answer["operation"].as_str()
                {
                    allowed.push_back(operation.to_owned());
                }
            } else if *word == steps.start || *word == steps.start_empty {
                notify_update(
                    session_id,
                    SessionUpdate::ToolCall(
                        ToolCall::new(id, call.tool.as_str()).status(ToolCallStatus::InProgress),
                    ),
                );
            } else if *word == steps.complete {
                update(ToolCallStatus::Completed);
            } else if *word == steps.fail {
                update(ToolCallStatus::Failed);
            } else if *word == steps.report {
                let operation = allowed
                    .pop_front()
                    .expect("report follows an allowed check");
                let reported = json!({"operation": operation, "outcome": completed});
                let _ = self.hook(report, reported).await;
            } else if *word == steps.wait_cancel {
                notify_update(
                    session_id,
                    SessionUpdate::AgentThoughtChunk(text_chunk(&FAKE.replies.thought)),
                );
                while !cancel.load(Ordering::SeqCst) {
                    tokio::time::sleep(self.delay()).await;
                }
            } else {
                panic!("unknown hook step {word}");
            }
        }
        answers
    }

    /// Asks the question Hermes asks about a command it finds dangerous, showing `shown`.
    async fn command_question(&self, session_id: &str, tool_call_id: &str, shown: &str) -> String {
        let p = &FAKE.permission;
        let text = format!("{}\n$ {shown}", p.description);
        let request = RequestPermissionRequest::new(
            session_id.to_owned(),
            ToolCallUpdate::new(
                tool_call_id.to_owned(),
                ToolCallUpdateFields::new()
                    .title(format!("{}: {shown}", p.description))
                    .kind(ToolKind::Execute)
                    .content(vec![ToolCallContent::from(text)])
                    .raw_input(json!({
                        "command": shown,
                        &p.description_field: p.description,
                    })),
            ),
            vec![
                PermissionOption::new(
                    p.allow.id.as_str(),
                    p.allow.name.as_str(),
                    PermissionOptionKind::AllowOnce,
                ),
                PermissionOption::new(
                    p.reject.id.as_str(),
                    p.reject.name.as_str(),
                    PermissionOptionKind::RejectOnce,
                ),
            ],
        );
        self.settle(self.ask(self.permission_id(false), &request))
            .await
    }

    /// A tool call no check allowed: it completes (`open: false`), or starts with an empty id
    /// and never ends (`open: true`).
    fn unchecked_call(session_id: &str, open: bool) {
        let unchecked = &FAKE.hook.unchecked;
        let id = if open {
            ""
        } else {
            unchecked.tool_call_id.as_str()
        };
        notify_update(
            session_id,
            SessionUpdate::ToolCall(
                ToolCall::new(id, unchecked.title.as_str()).status(ToolCallStatus::InProgress),
            ),
        );
        if !open {
            notify_update(
                session_id,
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    id,
                    ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
                )),
            );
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

        if self.args.end_turn_after_cancel {
            self.end_turn_after_cancel(&id, &session_id, &cancel).await;
            return;
        }

        let (keywords, replies) = (&FAKE.keywords, &FAKE.replies);
        let reply = if let Some(reply) = &self.args.held_reply {
            reply.clone()
        } else if keyword == keywords.slow {
            let mut i = 1u64;
            let pause = self
                .delay()
                .max(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms));
            while !cancel.load(Ordering::SeqCst) {
                let tick = fill(&replies.tick, &[("n", &i.to_string())]);
                notify_update(
                    &session_id,
                    SessionUpdate::AgentMessageChunk(text_chunk(&tick)),
                );
                i += 1;
                tokio::time::sleep(pause).await;
            }
            return respond(
                &id,
                Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
            );
        } else if keyword == keywords.crash {
            notify_update(
                &session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(&replies.crash)),
            );
            eprintln!("evy-fake-agent: crashing on purpose");
            std::process::exit(FAKE.agent.exit_codes.crash);
        } else if keyword == keywords.fail {
            return respond(
                &id,
                Err((RPC.codes.internal_error, replies.failure.clone())),
            );
        } else if keyword == keywords.noise {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", replies.noise);
            let _ = out.flush();
            replies.echo(trimmed)
        } else if let Some(reply) = self.permission_scenario(&keyword, &session_id).await {
            reply
        } else if keyword == keywords.checked_call {
            self.checked_call(&session_id).await
        } else if keyword == keywords.checked_question || keyword == keywords.checked_question_other
        {
            (self.checked_question(&session_id, keyword == keywords.checked_question_other)).await
        } else if keyword == keywords.unchecked_call || keyword == keywords.unchecked_open {
            Self::unchecked_call(&session_id, keyword == keywords.unchecked_open);
            replies.echo(trimmed)
        } else if keyword == keywords.hook_steps {
            let answers = self.hook_steps(&session_id, &rest, &cancel).await;
            if answers.is_empty() {
                replies.echo(trimmed)
            } else {
                answers.join("\n")
            }
        } else if keyword == keywords.recall {
            let key = rest.join(" ");
            self.recall(&session_id, &key)
        } else {
            replies.echo(trimmed)
        };

        notify_update(
            &session_id,
            SessionUpdate::AgentThoughtChunk(text_chunk(&replies.thought)),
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
            if i == mid && keyword == keywords.unknown_update {
                let unknown = &FAKE.unknown;
                send(&json!({
                    "jsonrpc": RPC.jsonrpc,
                    "method": ACP.methods.session_update,
                    "params": {"sessionId": session_id, "update": {"sessionUpdate": unknown.update, "detail": unknown.update_detail}},
                }));
            }
            notify_update(
                &session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(chunk)),
            );
            tokio::time::sleep(self.delay()).await;
        }
        // Held by the test (`FakeAdapter::hold_turns`): the reply has streamed, its end waits.
        let hold = turn_hold_path(&self.args.state_dir);
        while !cancel.load(Ordering::SeqCst) && hold.exists() {
            tokio::time::sleep(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms)).await;
        }
        if cancel.load(Ordering::SeqCst) {
            return respond(
                &id,
                Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
            );
        }

        let usage = &FAKE.agent.usage;
        let tokens = |text: &str| text.len() / usage.chars_per_token + usage.per_message;
        let used = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get_mut(&session_id) {
                Some(session) => {
                    session.messages.push(Message {
                        role: FAKE.session_files.user_role.clone(),
                        text: text.clone(),
                    });
                    session.messages.push(Message {
                        role: FAKE.session_files.assistant_role.clone(),
                        text: reply.clone(),
                    });
                    let used: usize = session.messages.iter().map(|m| tokens(&m.text)).sum();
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
            SessionUpdate::UsageUpdate(UsageUpdate::new(used, FAKE.agent.context_tokens)),
        );

        if self.args.held_reply.is_some() {
            let release = reply_release_path(&self.args.state_dir, &session_id);
            let delay = Duration::from_millis(FAKE.agent.minimum_slow_delay_ms);
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return respond(
                        &id,
                        Ok(to_value(&PromptResponse::new(StopReason::Cancelled))),
                    );
                }
                if std::fs::remove_file(&release).is_ok() {
                    break;
                }
                tokio::time::sleep(delay).await;
            }
        }

        let mut result = if keyword == keywords.unknown_stop {
            json!({"stopReason": FAKE.unknown.stop})
        } else {
            to_value(&PromptResponse::new(StopReason::EndTurn))
        };
        // Extra field, as Hermes sends.
        result["usage"] = json!({"inputTokens": used, "outputTokens": tokens(&reply), "totalTokens": used + usage.total_extra});
        respond(&id, Ok(result));

        if keyword == keywords.trailing {
            notify_update(
                &session_id,
                SessionUpdate::AgentMessageChunk(text_chunk(&replies.late)),
            );
        }
    }

    /// One chunk so the turn is streaming, then a normal `end_turn` once cancel arrives.
    async fn end_turn_after_cancel(&self, id: &Value, session_id: &str, cancel: &AtomicBool) {
        notify_update(
            session_id,
            SessionUpdate::AgentMessageChunk(text_chunk(&FAKE.replies.thought)),
        );
        let pause = self
            .delay()
            .max(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms));
        while !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(pause).await;
        }
        respond(id, Ok(to_value(&PromptResponse::new(StopReason::EndTurn))));
    }

    /// Runs the permission scenario `keyword` selects and returns the reply text, or `None` if
    /// the keyword is not one of them.
    async fn permission_scenario(&self, keyword: &str, session_id: &str) -> Option<String> {
        let (k, p, replies) = (&FAKE.keywords, &FAKE.permission, &FAKE.replies);
        let approval = |tool_call: &str, allow: &str, reject: &str| {
            RequestPermissionRequest::new(
                session_id.to_owned(),
                ToolCallUpdate::new(
                    tool_call.to_owned(),
                    ToolCallUpdateFields::new()
                        .title(p.title.as_str())
                        .kind(ToolKind::Execute)
                        .raw_input(json!({"command": p.command})),
                ),
                vec![
                    PermissionOption::new(
                        allow.to_owned(),
                        p.allow.name.as_str(),
                        PermissionOptionKind::AllowOnce,
                    ),
                    PermissionOption::new(
                        reject.to_owned(),
                        p.reject.name.as_str(),
                        PermissionOptionKind::RejectOnce,
                    ),
                ],
            )
        };
        let usual = |tool_call: &str| approval(tool_call, &p.allow.id, &p.reject.id);
        let reply = if keyword == k.permission || keyword == k.permission_string_id {
            let id = self.permission_id(keyword == k.permission_string_id);
            self.settle(self.ask(id, &usual(&p.tool_call))).await
        } else if keyword == k.permission_two {
            let first = self.ask(self.permission_id(false), &usual(&p.tool_call));
            let second = self.ask(self.permission_id(false), &usual(&p.second_tool_call));
            let first = self.settle(first).await;
            let second = self.settle(second).await;
            format!("{first}{}{second}", replies.permission_separator)
        } else if keyword == k.permission_withdraw {
            // Not awaited: the prompt finishes while the request is still open.
            self.ask(self.permission_id(false), &usual(&p.tool_call));
            replies.permission_withdrawn.clone()
        } else if keyword == k.permission_empty_option {
            let request = approval(&p.tool_call, "", &p.reject.id);
            self.settle(self.ask(self.permission_id(false), &request))
                .await
        } else if keyword == k.permission_duplicate_option {
            let request = approval(&p.tool_call, &p.allow.id, &p.allow.id);
            self.settle(self.ask(self.permission_id(false), &request))
                .await
        } else if keyword == k.permission_replay {
            let (id, request) = (self.permission_id(false), usual(&p.tool_call));
            let ask = self.ask(id.clone(), &request);
            send_permission(&id, &request);
            self.settle(ask).await
        } else if keyword == k.permission_disconnect {
            self.ask(self.permission_id(false), &usual(&p.tool_call));
            eprintln!("evy-fake-agent: exiting with a permission request open");
            std::process::exit(FAKE.agent.exit_codes.crash);
        } else if keyword == k.permission_clarify {
            let choices = p
                .clarify
                .choices
                .iter()
                .map(|choice| {
                    PermissionOption::new(
                        choice.id.as_str(),
                        choice.name.as_str(),
                        PermissionOptionKind::AllowOnce,
                    )
                })
                .collect();
            let request = RequestPermissionRequest::new(
                session_id.to_owned(),
                ToolCallUpdate::new(
                    p.clarify.tool_call.as_str(),
                    ToolCallUpdateFields::new().title(p.clarify.title.as_str()),
                ),
                choices,
            );
            self.settle(self.ask(self.permission_id(false), &request))
                .await
        } else if keyword == k.permission_card {
            let status = |name: &str| -> ToolCallStatus {
                serde_json::from_value(json!(name)).expect("fixture names a tool call status")
            };
            let ask = self.ask(self.permission_id(false), &usual(&p.tool_call));
            notify_update(
                session_id,
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    p.tool_call.as_str(),
                    ToolCallUpdateFields::new().title(p.title.as_str()),
                )),
            );
            notify_update(
                session_id,
                SessionUpdate::ToolCall(ToolCall::new(p.tool_call.as_str(), p.title.as_str())),
            );
            notify_update(
                session_id,
                SessionUpdate::ToolCall(
                    ToolCall::new(p.card.tool_call.as_str(), p.card.title.as_str())
                        .status(status(&p.card.started)),
                ),
            );
            let reply = self.settle(ask).await;
            notify_update(
                session_id,
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    p.card.tool_call.as_str(),
                    ToolCallUpdateFields::new().status(status(&p.card.finished)),
                )),
            );
            reply
        } else {
            return None;
        };
        Some(reply)
    }

    fn permission_id(&self, string_id: bool) -> Value {
        let n = self.next_request.fetch_add(1, Ordering::SeqCst);
        let permission = &FAKE.permission;
        if string_id {
            json!(fill(&permission.string_id, &[("n", &n.to_string())]))
        } else {
            json!(permission.numeric_offset + n)
        }
    }

    fn ask(&self, id: Value, request: &RequestPermissionRequest) -> Ask {
        let (tx, answer) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.to_string(), tx);
        send_permission(&id, request);
        Ask { id, answer }
    }

    /// Waits for the answer, keeps counting responses for a moment, reports on stderr and
    /// returns the reply text: the exact outcome and how many responses arrived.
    async fn settle(&self, ask: Ask) -> String {
        let replies = &FAKE.replies;
        let outcome = match ask.answer.await {
            Ok(response) => {
                let outcome = &response["result"]["outcome"];
                match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
                    (Some(_), Some(option)) => replies.permission_selected(option),
                    (Some(name), None) => name.to_owned(),
                    (None, _) => format!("unexpected answer {response}"),
                }
            }
            Err(_) => replies.permission_unanswered.clone(),
        };
        tokio::time::sleep(Duration::from_millis(FAKE.permission.count_window_ms)).await;
        let key = ask.id.to_string();
        let responses = self
            .responses
            .lock()
            .unwrap()
            .get(&key)
            .copied()
            .unwrap_or_default();
        eprintln!("{}", replies.permission_report(&key, &outcome, responses));
        replies.permission(&outcome, responses)
    }

    /// `Your <key> is <value>.` from the newest message containing `<key> is <value>`.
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
