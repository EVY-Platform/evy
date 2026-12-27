//! The scripted model: a fixture Ollama on an ephemeral loopback port that answers the packaged
//! runtimes' OpenAI-style completions from a [`Script`], so a live test decides every tool call
//! and every word the "model" says. A reply can also stop halfway and hold its stream open until
//! the test releases it ([`Reply::Held`]).
//!
//! The server (routes, version, completion envelope and the environment that points EVY at it)
//! is the `model` section of `config/fixtures/host/live_tools.json`. Ambient Ollama and model
//! overrides are cleared, and the packaged default Ollama port is held so a request that
//! ignored the override is counted. A test that checks for such requests fails if the port was
//! taken: quit Ollama, and run the tests one at a time (`--test-threads=1`).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use evy_host::config::{Environment, Settings};
use evy_test_support::timing::TIMING;
use futures::{StreamExt as _, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::live::{LIVE, RECALL};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    /// Loopback, port 0: the OS assigns the fixture Ollama's port.
    listener: SocketAddr,
    /// `{addr}` is the assigned listener address.
    origin: String,
    /// `config/env.json` targets cleared from the ambient environment.
    isolated_targets: Vec<String>,
    /// The `config/env.json` target that points EVY at the fixture.
    origin_target: String,
    ollama: Ollama,
    completion: Completion,
    reading: Reading,
}

/// EVY's reading of what the owner asked for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    /// What only a reading's request has, as a JSON pointer.
    schema: String,
    /// The reply that finds nothing.
    nothing: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ollama {
    routes: Routes,
    version: String,
    architecture: String,
    owned_by: String,
    created: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Routes {
    version: String,
    tags: String,
    ps: String,
    show: String,
    /// Makes EVY's copy of the model.
    create: String,
    models: String,
    completions: String,
    /// Ollama's native chat, which EVY itself uses to read the owner's request and to name a
    /// page's subject.
    chat: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    id: String,
    /// `{tool}` is the called tool.
    tool_call_id: String,
    usage: Value,
}

static SERVER: LazyLock<Server> = LazyLock::new(|| {
    let fixture: Value = super::live::fixture(
        "live_tools.json",
        include_str!("../../../../config/fixtures/host/live_tools.json"),
    );
    serde_json::from_value(fixture["model"].clone())
        .unwrap_or_else(|e| panic!("fixture live_tools.json model is invalid: {e}"))
});

/// `plain_question` of `config/model.json`: the full check of a model asks it.
static PLAIN_QUESTION: LazyLock<Value> = LazyLock::new(|| {
    let model: Value = serde_json::from_str(include_str!("../../../../config/model.json")).unwrap();
    model["plain_question"].clone()
});

/// The message whose reading the full check asks for: `check` of `config/contracts/intent.json`.
static CHECKED_MESSAGE: LazyLock<String> = LazyLock::new(|| {
    let json = include_str!("../../../../config/contracts/intent.json");
    let intent: Value = serde_json::from_str(json).unwrap();
    intent["check"]["message"].as_str().unwrap().to_owned()
});

fn env_name(target: &str) -> String {
    let env: Value = serde_json::from_str(include_str!("../../../../config/env.json")).unwrap();
    env["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variable| variable["target"] == target)
        .and_then(|variable| variable["name"].as_str())
        .unwrap_or_else(|| panic!("config/env.json has no {target} variable"))
        .to_owned()
}

/// One completion request as a script sees it.
pub(crate) struct Turn<'a> {
    pub request: &'a Value,
    /// The last user message's content, as JSON text.
    pub prompt: String,
    /// The tool results that followed that user message, in order.
    pub results: Vec<&'a Value>,
}

impl Turn<'_> {
    /// Whether the runtime offers the model a tool whose name ends with `tool`.
    pub(crate) fn offers(&self, tool: &str) -> bool {
        (offered(self.request).iter()).any(|name| name.ends_with(tool))
    }
}

/// The names of the tools `request` offers the model.
pub(crate) fn offered(request: &Value) -> Vec<&str> {
    (request["tools"].as_array().into_iter().flatten())
        .filter_map(|definition| definition["function"]["name"].as_str())
        .collect()
}

/// One scripted tool call. `tool` is matched against the end of an advertised tool name, so a
/// script names `schedule_create` whatever prefix the runtime's MCP bridge adds.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolCall {
    pub tool: String,
    pub arguments: Value,
    /// The call's id; `None` derives it from the tool name (`completion.tool_call_id`).
    pub id: Option<String>,
}

impl ToolCall {
    pub(crate) fn new(tool: &str, arguments: Value) -> ToolCall {
        ToolCall {
            tool: tool.to_owned(),
            arguments,
            id: None,
        }
    }
}

pub(crate) enum Reply {
    Say(String),
    /// One assistant message with these tool calls (several: simultaneous calls).
    Call(Vec<ToolCall>),
    /// Streams `start`, then keeps the stream open until the test calls [`Hold::release`], which
    /// sends `rest` and ends the reply. Only for a request that streams.
    Held {
        start: String,
        rest: String,
        hold: Hold,
    },
}

/// The test's hand on every [`Reply::Held`] made with it: a test that acts once it saw the start
/// acts mid-reply. Clones share it.
#[derive(Clone)]
pub(crate) struct Hold {
    released: watch::Sender<bool>,
    /// How many held streams a runtime is still reading.
    open: watch::Sender<usize>,
}

/// Counts one held stream until it ends or the runtime closes its connection.
struct OpenStream(watch::Sender<usize>);

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}

impl Hold {
    fn new() -> Hold {
        Hold {
            released: watch::Sender::new(false),
            open: watch::Sender::new(0),
        }
    }

    /// Lets every held reply, and any later one, run to its end.
    pub(crate) fn release(&self) {
        self.released.send_replace(true);
    }

    pub(crate) fn open(&self) -> usize {
        *self.open.borrow()
    }

    /// Waits until no runtime reads a held reply any more: a stopped turn must also stop the
    /// model.
    pub(crate) async fn wait_closed(&self) {
        let mut open = self.open.subscribe();
        tokio::time::timeout(TIMING.shutdown(), open.wait_for(|open| *open == 0))
            .await
            .expect("a runtime still reads the held reply")
            .unwrap();
    }

    /// `start` at once, and `rest` after the release. Dropped unfinished when the runtime closes
    /// its connection.
    fn stream(&self, start: String, rest: String) -> Body {
        self.open.send_modify(|open| *open += 1);
        let open = OpenStream(self.open.clone());
        let mut released = self.released.subscribe();
        let rest = async move {
            let _open = open;
            // Fails only when every handle is gone, and then nothing can release the stream.
            if released.wait_for(|released| *released).await.is_err() {
                return Err(std::io::Error::other("the test dropped the held reply"));
            }
            Ok(rest)
        };
        Body::from_stream(stream::iter([Ok(start)]).chain(stream::once(rest)))
    }
}

/// Decides every completion. Implementations hold their own scenario state.
pub(crate) trait Script: Send + Sync + 'static {
    fn reply(&self, turn: &Turn<'_>) -> Reply;

    /// The content of EVY's own `/api/chat` call (the whole request body in). `None`: a reading of
    /// what the owner asked for finds nothing in it, and any other call is answered as an Ollama
    /// without the model would.
    fn chat(&self, _request: &Value) -> Option<String> {
        None
    }
}

/// A model that knows only what the runtime sends it. It answers [`RECALL`]'s question with the
/// code if an earlier message of the owner in that request holds it, `pong` ([`LIVE`]) with pong,
/// the question for the time after a call of EVY's tool, and the long prompt with a held reply. So
/// a right answer shows that the chat survived.
pub(crate) struct Remembers {
    hold: Hold,
}

impl Remembers {
    pub(crate) fn new() -> (Arc<Remembers>, Hold) {
        let hold = Hold::new();
        (Arc::new(Remembers { hold: hold.clone() }), hold)
    }
}

impl Script for Remembers {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        let asked = |prompt: &str| turn.prompt.contains(prompt);
        // A request without tools is not the chat's turn: Hermes asks for a title in the
        // background and quotes the prompt in it.
        if offered(turn.request).is_empty() {
            return Reply::Say(LIVE.other_answer.clone());
        }
        if asked(&LIVE.held.prompt) {
            return Reply::Held {
                start: LIVE.held.start.clone(),
                rest: LIVE.held.rest.clone(),
                hold: self.hold.clone(),
            };
        }
        if asked(&LIVE.pong.prompt) {
            return Reply::Say(LIVE.pong.reply.clone());
        }
        if asked(&LIVE.time.prompt) && turn.results.is_empty() {
            return Reply::Call(vec![ToolCall::new(&LIVE.time.tool, json!({}))]);
        }
        if asked(&RECALL.ask) {
            let messages = turn.request["messages"].as_array().unwrap();
            let told = (messages.iter().filter(|message| message["role"] == "user"))
                .any(|message| message["content"].to_string().contains(&RECALL.code));
            if told {
                return Reply::Say(RECALL.code.clone());
            }
        }
        Reply::Say(LIVE.other_answer.clone())
    }
}

/// What the fixture answers with (the model and context of the settings under test) and what it
/// saw.
pub(crate) struct FixtureState {
    /// The copy that the first EVY makes, and the name every copy is loaded under.
    pub model: String,
    /// The model it is made from.
    base: String,
    /// The names of the copies that were made.
    copies: Mutex<Vec<String>>,
    pub context: u64,
    pub completions: AtomicUsize,
    /// The tool names of the latest completion request that advertised any: what the runtime
    /// actually offers the model.
    pub advertised: Mutex<Vec<String>>,
    /// Every completion request body, as JSON text: everything the runtime showed the model.
    bodies: Mutex<Vec<String>>,
    script: Arc<dyn Script>,
}

pub(crate) struct ModelFixture {
    pub state: Arc<FixtureState>,
    /// The host settings, pointing at this fixture.
    pub settings: Settings,
    /// Holds the packaged default Ollama port, counting connections to it, or says why it cannot.
    sentinel: std::io::Result<(Arc<AtomicUsize>, JoinHandle<()>)>,
    task: JoinHandle<()>,
}

impl ModelFixture {
    pub(crate) async fn start(script: Arc<dyn Script>) -> Self {
        let listener = tokio::net::TcpListener::bind(SERVER.listener)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        // The real environment, minus anything that could point the runtimes elsewhere.
        let mut env = super::live::on_installed_programs(Environment::from_process());
        for target in &SERVER.isolated_targets {
            env = env.without(env_name(target));
        }
        let origin = SERVER.origin.replace("{addr}", &addr.to_string());
        let env = env.with(env_name(&SERVER.origin_target), origin);
        let settings = Settings::resolve(&env).expect("fixture settings");
        let sentinel = Self::hold_default_port().await;
        let state = Arc::new(FixtureState {
            model: settings.model().id().to_owned(),
            base: settings.model().base().to_owned(),
            copies: Mutex::default(),
            context: settings.model().ollama_context(),
            completions: AtomicUsize::default(),
            advertised: Mutex::default(),
            bodies: Mutex::default(),
            script,
        });
        let routes = &SERVER.ollama.routes;
        let router = Router::new()
            .route(&routes.version, get(|| async { Json(json!({"version": SERVER.ollama.version})) }))
            .route(&routes.tags, get(tags))
            .route(&routes.create, post(|State(s): State<Arc<FixtureState>>, Json(asked): Json<Value>| async move {
                s.copies.lock().unwrap().push(asked["model"].as_str().unwrap().to_owned());
                Json(json!({"status": "success"}))
            }))
            .route(&routes.ps, get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"models": [{"name": s.model, "digest": s.model, "context_length": s.context}]})) }))
            .route(&routes.show, post(|State(s): State<Arc<FixtureState>>| async move {
                let arch = &SERVER.ollama.architecture;
                Json(json!({"parameters": format!("num_ctx {}", s.context), "model_info": {"general.architecture": arch, format!("{arch}.context_length"): s.context}}))
            }))
            .route(&routes.models, get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"data": [{"id": s.model, "object": "model", "created": SERVER.ollama.created, "owned_by": SERVER.ollama.owned_by}]})) }))
            .route(&routes.completions, post(completion))
            .route(&routes.chat, post(native_chat))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            state,
            settings,
            sentinel,
            task,
        }
    }

    /// Hold the packaged default Ollama port, so a request that ignored the override is seen. An
    /// occupied port belongs to a real service: leave it alone, and
    /// [`Self::assert_default_port_untouched`] fails.
    async fn hold_default_port() -> std::io::Result<(Arc<AtomicUsize>, JoinHandle<()>)> {
        let defaults = Settings::defaults();
        let url = defaults.model().ollama().url();
        let port = url.port_or_known_default().expect("Ollama's port");
        let listener = tokio::net::TcpListener::bind((SERVER.listener.ip(), port)).await?;
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let task = tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        Ok((hits, task))
    }

    pub(crate) fn assert_default_port_untouched(&self) {
        match &self.sentinel {
            Ok((hits, _)) => assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "a request went to the packaged default Ollama port"
            ),
            Err(e) => panic!(
                "the packaged default Ollama port could not be watched ({e}): quit Ollama, and run \
                 the tests with --test-threads=1"
            ),
        }
    }

    pub(crate) fn completions(&self) -> usize {
        self.state.completions.load(Ordering::SeqCst)
    }

    /// How many completion requests carried `needle`: whether the runtime handed those bytes to
    /// the model (in a tool result or anywhere else).
    pub(crate) fn saw(&self, needle: &str) -> usize {
        let bodies = self.state.bodies.lock().unwrap();
        bodies.iter().filter(|body| body.contains(needle)).count()
    }

    /// The message lists for completions whose latest user message is this prompt.
    pub(crate) fn messages_for(&self, prompt: &str) -> Vec<Vec<Value>> {
        self.state
            .bodies
            .lock()
            .unwrap()
            .iter()
            .filter_map(|body| {
                let request: Value = serde_json::from_str(body).unwrap();
                let messages = request["messages"].as_array()?;
                let latest = messages.iter().rfind(|message| message["role"] == "user")?;
                latest["content"]
                    .to_string()
                    .contains(prompt)
                    .then(|| messages.clone())
            })
            .collect()
    }

    pub(crate) fn advertised(&self) -> Vec<String> {
        let mut names = self.state.advertised.lock().unwrap().clone();
        names.sort();
        names
    }
}

impl Drop for ModelFixture {
    fn drop(&mut self) {
        self.task.abort();
        if let Ok((_, task)) = &self.sentinel {
            task.abort();
        }
    }
}

async fn tags(State(state): State<Arc<FixtureState>>) -> Json<Value> {
    let mut models = vec![json!({"name": state.base, "digest": state.base})];
    // Copies of one model with one context have one digest.
    let copies = state.copies.lock().unwrap();
    models.extend((copies.iter()).map(|name| json!({"name": name, "digest": state.model})));
    Json(json!({ "models": models }))
}

async fn completion(
    State(state): State<Arc<FixtureState>>,
    Json(request): Json<Value>,
) -> Response {
    if request["messages"][0]["content"] == PLAIN_QUESTION["ask"] {
        // The warm-up of the model's check.
        let answer = json!({"role": "assistant", "content": PLAIN_QUESTION["answer"]});
        return openai_reply(&request, &state.model, &answer, "stop");
    }
    state.completions.fetch_add(1, Ordering::SeqCst);
    state.bodies.lock().unwrap().push(request.to_string());
    let model = state.model.as_str();
    let Some(messages) = request["messages"].as_array() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(user) = messages
        .iter()
        .rposition(|message| message["role"] == "user")
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let advertised = offered(&request);
    if !advertised.is_empty() {
        *state.advertised.lock().unwrap() = advertised.iter().map(|n| (*n).to_owned()).collect();
    }
    let turn = Turn {
        request: &request,
        prompt: messages[user]["content"].to_string(),
        results: messages[user + 1..]
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect(),
    };
    let calls = match state.script.reply(&turn) {
        Reply::Say(answer) => {
            return openai_reply(
                &request,
                model,
                &json!({"role":"assistant", "content": answer}),
                "stop",
            );
        }
        Reply::Held { start, rest, hold } => {
            if request["stream"] != true {
                eprintln!("a held reply needs a request that streams");
                return StatusCode::UNPROCESSABLE_ENTITY.into_response();
            }
            let delta = |content: String| json!({"role": "assistant", "content": content});
            let start = event(model, &delta(start), None);
            let rest = event(model, &delta(rest), None) + &end(model, "stop");
            return event_stream(hold.stream(start, rest));
        }
        Reply::Call(calls) => calls,
    };
    let mut tool_calls = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let tool = call.tool.as_str();
        let Some(name) = advertised.iter().find(|name| name.ends_with(tool)) else {
            eprintln!("packaged runtime did not advertise {tool}");
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        };
        let id = call
            .id
            .clone()
            .unwrap_or_else(|| SERVER.completion.tool_call_id.replace("{tool}", tool));
        tool_calls.push(json!({
            "index": index, "id": id, "type": "function",
            "function": {"name": name, "arguments": call.arguments.to_string()},
        }));
    }
    openai_reply(
        &request,
        model,
        &json!({"role": "assistant", "tool_calls": tool_calls}),
        "tool_calls",
    )
}

/// A valid reading of any message that finds nothing in it: no request and no prohibition.
pub(crate) fn finds_nothing() -> String {
    SERVER.reading.nothing.to_string()
}

/// EVY's own call: answered from the script, as Ollama's native chat answers. The questions of the
/// model's check are no script's, and a reading the script does not answer finds nothing.
async fn native_chat(
    State(state): State<Arc<FixtureState>>,
    Json(request): Json<Value>,
) -> Response {
    let checked = request["messages"][0]["content"] == PLAIN_QUESTION["ask"];
    let reads = request.pointer(&SERVER.reading.schema).is_some();
    let asked = request["messages"][1]["content"].as_str();
    let content = if checked {
        PLAIN_QUESTION["answer"].as_str().map(str::to_owned)
    } else if reads && asked.is_some_and(|asked| asked.contains(&*CHECKED_MESSAGE)) {
        Some(finds_nothing())
    } else {
        (state.script.chat(&request)).or_else(|| reads.then(finds_nothing))
    };
    match content {
        Some(content) => Json(json!({
            "model": state.model,
            "message": {"role": "assistant", "content": content},
            "done": true,
        }))
        .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn openai_reply(request: &Value, model: &str, message: &Value, finish: &str) -> Response {
    let (completion, ollama) = (&SERVER.completion, &SERVER.ollama);
    if request["stream"] != true {
        return Json(json!({
            "id": completion.id, "object": "chat.completion", "created": ollama.created, "model": model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": completion.usage,
        }))
        .into_response();
    }
    event_stream(event(model, message, None) + &end(model, finish))
}

/// One event of a streamed reply.
fn event(model: &str, delta: &Value, finish: Option<&str>) -> String {
    let (completion, ollama) = (&SERVER.completion, &SERVER.ollama);
    let event = json!({
        "id": completion.id, "object": "chat.completion.chunk", "created": ollama.created, "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {event}\n\n")
}

/// The last events of a streamed reply.
fn end(model: &str, finish: &str) -> String {
    event(model, &json!({}), Some(finish)) + "data: [DONE]\n\n"
}

fn event_stream(body: impl Into<Body>) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], body.into()).into_response()
}
