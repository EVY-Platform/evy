//! Packaged Pi/Hermes MCP check with deterministic OpenAI responses from a fixture Ollama on an
//! ephemeral loopback port, injected through `EVY_OLLAMA_URL` (ambient Ollama and model
//! overrides are ignored). Requires Docker; no model, accounts or free port needed.
//! Run with `cargo test -p evy-host --test live_tools -- --ignored --nocapture`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use evy_host::api::{Command, Event, LogLevel, RuntimeState};
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::engine::{Engine, EngineHandle};
use evy_host::record::TurnBody;
use evy_host::runtime::RuntimeKind;
use evy_host::schedule::{RunState, ScheduleStatus};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{ContainerGuard, Dir};

const CREATE: &str = "Schedule the packaged test task in this chat.";
const RUN: &str = "Run our packaged test schedule now.";
const TASK: &str = "Respond with the packaged scheduler proof.";
const CREATED: &str = "Packaged schedule created.";
const RUN_QUEUED: &str = "Packaged schedule queued.";
const TASK_RESULT: &str = "Packaged scheduler proof complete.";
const BLOCKED_MUTATION: &str = "A scheduled turn cannot create, change or run schedules.";
const READY_TIMEOUT: Duration = Duration::from_secs(240);
const TURN_TIMEOUT: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn packaged_tools_run_the_same_schedule_after_a_runtime_switch() {
    let model = ModelFixture::start().await;
    let dir = Dir::new();
    let containers = ContainerGuard::new(&[&dir]);
    let mut config =
        HostConfig::new("Tools proof", &dir.path).with_settings(model.settings.clone());
    config.runtime = Some(RuntimeKind::Pi);
    config.no_relay = true;
    let mut host = Engine::start(config).unwrap();
    // The first snapshot already shows the resolved origin and model.
    let expected = model.settings.model();
    assert_eq!(
        host.snapshot.borrow().model.endpoint,
        expected.ollama().base()
    );
    assert_eq!(host.snapshot.borrow().model.model, expected.id());
    wait_ready(&mut host, RuntimeKind::Pi).await;
    // Both managed profiles point at the fixture through the resolved container URL.
    let base = expected.container_base().as_str();
    let pi_models = dir.path.join("runtimes/pi/home/agent/models.json");
    let pi_models: Value = serde_json::from_slice(&std::fs::read(pi_models).unwrap()).unwrap();
    assert_eq!(pi_models["providers"]["ollama"]["baseUrl"], base);

    prompt(&host, None, CREATE);
    let created = wait_turn(&mut host, false).await;
    assert_eq!(created.runtime, RuntimeKind::Pi);
    assert_eq!(created.assistant_text.trim(), CREATED);
    assert_tool(&created, "schedule_create");
    let schedules = host.store.schedules().unwrap();
    assert_eq!(schedules.len(), 1);
    let schedule = &schedules[0];
    assert_eq!(schedule.conversation_id, created.conversation_id);
    assert_eq!(schedule.prompt, TASK);
    *model.state.schedule_id.lock().unwrap() = Some(schedule.id.clone());

    host.commands
        .send(Command::SwitchRuntime(RuntimeKind::Hermes))
        .unwrap();
    wait_ready(&mut host, RuntimeKind::Hermes).await;
    let hermes = std::fs::read_to_string(
        dir.path
            .join("runtimes/hermes/data/profiles/evy/config.yaml"),
    )
    .unwrap();
    assert!(hermes.contains(base), "{hermes}");

    prompt(&host, Some(created.conversation_id.clone()), RUN);
    let queued = wait_turn(&mut host, false).await;
    assert_eq!(queued.runtime, RuntimeKind::Hermes);
    assert_eq!(queued.assistant_text.trim(), RUN_QUEUED);
    assert_tool(&queued, "schedule_run");
    let finished = wait_turn(&mut host, true).await;
    assert_eq!(finished.runtime, RuntimeKind::Hermes);
    assert_eq!(finished.conversation_id, created.conversation_id);
    assert_eq!(finished.user_text, TASK);
    assert_eq!(finished.assistant_text.trim(), TASK_RESULT);
    assert_tool(&finished, "evy_time");
    assert!(finished.tool_activity.iter().any(|call| {
        call.output
            .as_ref()
            .is_some_and(|output| output.to_string().contains(BLOCKED_MUTATION))
    }));
    assert_eq!(
        host.store.schedule(&schedule.id).unwrap().unwrap().status,
        ScheduleStatus::Active
    );

    let occurrence = finished.scheduled.as_ref().unwrap();
    assert_eq!(occurrence.schedule_id, schedule.id);
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].occurrence, *occurrence);
    assert_eq!(
        runs[0].state,
        RunState::Completed {
            turn_id: finished.id
        }
    );

    host.commands.send(Command::Shutdown).unwrap();
    timeout(TURN_TIMEOUT, host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
    containers.assert_none_left().await;
    assert!(
        model
            .state
            .completions
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0,
        "no request reached the fixture"
    );
    model.assert_default_port_untouched();
}

fn prompt(host: &EngineHandle, conversation_id: Option<String>, text: &str) {
    host.commands
        .send(Command::SendPrompt {
            conversation_id,
            text: text.to_owned(),
        })
        .unwrap();
}

async fn wait_ready(host: &mut EngineHandle, runtime: RuntimeKind) {
    let state = timeout(
        READY_TIMEOUT,
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == runtime
                && snapshot.switch.is_none()
                && matches!(
                    snapshot.runtime.state,
                    RuntimeState::Ready | RuntimeState::Failed { .. }
                )
        }),
    )
    .await
    .map(|result| result.map(|snapshot| snapshot.runtime.state.clone()));
    drain_logs(host);
    assert!(
        state.is_ok(),
        "{runtime} readiness timed out: {:?}",
        host.snapshot.borrow()
    );
    assert_eq!(state.unwrap().unwrap(), RuntimeState::Ready);
}

async fn wait_turn(host: &mut EngineHandle, scheduled: bool) -> TurnBody {
    let turn = timeout(TURN_TIMEOUT, async {
        let mut started = false;
        while let Some(event) = host.events.recv().await {
            match event {
                Event::TurnStarted {
                    scheduled: from_schedule,
                    ..
                } => {
                    assert_eq!(from_schedule, scheduled);
                    started = true;
                }
                Event::TurnFailed { error, .. } => panic!("packaged turn failed: {error}"),
                Event::TurnFinished {
                    conversation_id,
                    turn_id,
                } => {
                    assert!(started, "turn finished without its start event");
                    return host
                        .store
                        .turns(&conversation_id)
                        .unwrap()
                        .into_iter()
                        .find(|turn| turn.id == turn_id)
                        .unwrap();
                }
                other => log_warnings(other),
            }
        }
        panic!("engine closed before the turn completed")
    })
    .await;
    turn.unwrap_or_else(|_| panic!("packaged turn timed out: {:?}", host.snapshot.borrow()))
}

fn drain_logs(host: &mut EngineHandle) {
    while let Ok(event) = host.events.try_recv() {
        log_warnings(event);
    }
}

fn log_warnings(event: Event) {
    if let Event::Log(line) = event
        && line.level >= LogLevel::Warn
    {
        // EVY answers every permission request with "cancelled", so a runtime that starts
        // asking before it calls an EVY tool would lose scheduling without any other sign.
        assert!(
            !line.message.contains("session/request_permission"),
            "a runtime asked for permission: {line}"
        );
        eprintln!("{line}");
    }
}

fn assert_tool(turn: &TurnBody, name: &str) {
    let call = turn
        .tool_activity
        .iter()
        .find(|call| {
            call.title
                .as_deref()
                .is_some_and(|title| title.ends_with(name))
        })
        .unwrap_or_else(|| panic!("expected {name} in {:?}", turn.tool_activity));
    assert_eq!(call.status.as_deref(), Some("completed"), "{call:?}");
    assert!(call.output.is_some(), "{call:?}");
}

/// What the fixture answers with: the model and context of the settings under test.
struct FixtureState {
    schedule_id: Mutex<Option<String>>,
    model: String,
    context: u64,
    completions: std::sync::atomic::AtomicUsize,
}

struct ModelFixture {
    state: Arc<FixtureState>,
    /// The host settings, pointing at this fixture.
    settings: Settings,
    /// Holds the packaged default Ollama port when it was free, counting connections to it.
    sentinel: Option<(Arc<std::sync::atomic::AtomicUsize>, JoinHandle<()>)>,
    task: JoinHandle<()>,
}

impl ModelFixture {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        // The real environment, minus anything that could point the runtimes elsewhere.
        let mut env = Environment::from_process();
        for name in [
            "EVY_OLLAMA_URL",
            "EVY_DOCKER_OLLAMA_URL",
            "EVY_MODEL",
            "EVY_OLLAMA_CONTEXT_LENGTH",
            "EVY_PI_CONTEXT_LENGTH",
        ] {
            env = env.without(name);
        }
        let env = env.with("EVY_OLLAMA_URL", format!("http://{addr}"));
        let settings = Settings::resolve(&env).expect("fixture settings");
        let sentinel = Self::hold_default_port().await;
        let state = Arc::new(FixtureState {
            schedule_id: Mutex::new(None),
            model: settings.model().id().to_owned(),
            context: settings.model().ollama_context(),
            completions: Default::default(),
        });
        let router = Router::new()
            .route("/api/version", get(|| async { Json(json!({"version": "0.40.21"})) }))
            .route("/api/tags", get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"models": [{"name": s.model}]})) }))
            .route("/api/ps", get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"models": [{"name": s.model, "context_length": s.context}]})) }))
            .route("/api/show", post(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"model_info": {"general.architecture": "qwen35", "qwen35.context_length": s.context}})) }))
            .route("/v1/models", get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"data": [{"id": s.model, "object": "model", "created": 0, "owned_by": "fixture"}]})) }))
            .route("/v1/chat/completions", post(completion))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            state,
            settings,
            sentinel,
            task,
        }
    }

    /// Hold the packaged default Ollama port when it is free, so a request that ignored the
    /// override would be seen. An occupied port belongs to a real service: leave it alone.
    async fn hold_default_port() -> Option<(Arc<std::sync::atomic::AtomicUsize>, JoinHandle<()>)> {
        let defaults = Settings::defaults();
        let url = defaults.model().ollama().url();
        let port = url.port_or_known_default()?;
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .ok()?;
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let task = tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        Some((hits, task))
    }

    fn assert_default_port_untouched(&self) {
        match &self.sentinel {
            Some((hits, _)) => assert_eq!(
                hits.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "a request went to the packaged default Ollama port"
            ),
            None => eprintln!("the default Ollama port is in use; left it untouched"),
        }
    }
}

impl Drop for ModelFixture {
    fn drop(&mut self) {
        self.task.abort();
        if let Some((_, task)) = &self.sentinel {
            task.abort();
        }
    }
}

async fn completion(
    State(state): State<Arc<FixtureState>>,
    Json(request): Json<Value>,
) -> Response {
    state
        .completions
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let schedule_id = &state.schedule_id;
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
    let prompt = messages[user]["content"].to_string();
    let mut results = messages[user + 1..]
        .iter()
        .filter(|message| message["role"] == "tool");
    let first_result = results.next();
    let (tool, arguments, answer, done) = if prompt.contains(CREATE) {
        (
            "schedule_create",
            json!({"prompt": TASK, "starts_at": "2099-01-01T09:00", "time_zone": "Australia/Sydney", "recurrence": "once"}),
            CREATED,
            first_result.is_some(),
        )
    } else if prompt.contains(RUN) {
        (
            "schedule_run",
            json!({"id": schedule_id.lock().unwrap().as_deref()}),
            RUN_QUEUED,
            first_result.is_some(),
        )
    } else if prompt.contains(TASK) {
        if first_result.is_some() {
            ("evy_time", json!({}), TASK_RESULT, results.next().is_some())
        } else {
            (
                "schedule_pause",
                json!({"id": schedule_id.lock().unwrap().as_deref()}),
                TASK_RESULT,
                false,
            )
        }
    } else {
        // Hermes may send its own background title requests to the configured model.
        return openai_reply(
            &request,
            model,
            json!({"role":"assistant", "content":"Packaged scheduler test"}),
            "stop",
        );
    };
    if done {
        return openai_reply(
            &request,
            model,
            json!({"role":"assistant", "content":answer}),
            "stop",
        );
    }
    let name = request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|definition| definition["function"]["name"].as_str())
        .find(|name| name.ends_with(tool));
    let Some(name) = name else {
        eprintln!("packaged runtime did not advertise {tool}");
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    openai_reply(
        &request,
        model,
        json!({
            "role": "assistant",
            "tool_calls": [{"index": 0, "id": format!("call_{tool}"), "type": "function",
                            "function": {"name": name, "arguments": arguments.to_string()}}],
        }),
        "tool_calls",
    )
}

fn openai_reply(request: &Value, model: &str, message: Value, finish: &str) -> Response {
    if request["stream"] != true {
        return Json(json!({
            "id": "chatcmpl-fixture", "object": "chat.completion", "created": 0, "model": model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70},
        }))
        .into_response();
    }
    let mut body = String::new();
    for (delta, reason) in [(message, None), (json!({}), Some(finish))] {
        let event = json!({
            "id": "chatcmpl-fixture", "object": "chat.completion.chunk", "created": 0, "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
        });
        body.push_str(&format!("data: {event}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}
