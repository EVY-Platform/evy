//! Packaged Pi/Hermes MCP check with deterministic OpenAI responses on the project's normal
//! Ollama port. Requires Docker and an unused loopback port 11434. No model or accounts needed.
//! Run with `cargo test -p evy-host --test live_tools -- --ignored --nocapture`.

use std::process::Command as Process;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use evy_host::api::{Command, Event, LogLevel, RuntimeState};
use evy_host::config::{HostConfig, host_id};
use evy_host::engine::{Engine, EngineHandle};
use evy_host::model::{CONTEXT_LENGTH, MODEL_NAME};
use evy_host::record::TurnBody;
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{RuntimeKind, container_name};
use evy_host::schedule::{RunState, ScheduleStatus};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio::time::timeout;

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
#[ignore = "requires Docker and a free port 11434 for the deterministic model fixture"]
async fn packaged_tools_run_the_same_schedule_after_a_runtime_switch() {
    let model = ModelFixture::start().await;
    let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut config = HostConfig::new("Tools proof", directory.path());
    config.runtime = Some(RuntimeKind::Pi);
    config.no_relay = true;
    let id = host_id(&config.layout().load_or_create_secret_key().unwrap());
    let containers = Containers::new(&id);
    let mut host = Engine::start(config).unwrap();
    wait_ready(&mut host, RuntimeKind::Pi).await;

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
    *model.schedule_id.lock().unwrap() = Some(schedule.id.clone());

    host.commands
        .send(Command::SwitchRuntime(RuntimeKind::Hermes))
        .unwrap();
    wait_ready(&mut host, RuntimeKind::Hermes).await;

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
    containers.assert_stopped().await;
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

struct Containers {
    docker: Docker,
    names: [String; 2],
}

impl Containers {
    fn new(id: &str) -> Self {
        Self {
            docker: Docker::locate().expect("Docker CLI"),
            names: RuntimeKind::ALL.map(|kind| container_name(id, kind)),
        }
    }

    async fn assert_stopped(&self) {
        for name in &self.names {
            assert!(
                self.docker.ps_names(name).await.unwrap().is_empty(),
                "container {name} is still present"
            );
        }
    }
}

impl Drop for Containers {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = Process::new(self.docker.binary())
                .args(["rm", "-f", name])
                .output();
        }
    }
}

struct ModelFixture {
    schedule_id: Arc<Mutex<Option<String>>>,
    task: JoinHandle<()>,
}

impl ModelFixture {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:11434")
            .await
            .expect("live_tools requires an unused local Ollama port (11434)");
        let schedule_id = Arc::new(Mutex::new(None));
        let router = Router::new()
            .route("/api/version", get(|| async { Json(json!({"version": "0.40.21"})) }))
            .route("/api/tags", get(|| async { Json(json!({"models": [{"name": MODEL_NAME}]})) }))
            .route("/api/ps", get(|| async { Json(json!({"models": [{"name": MODEL_NAME, "context_length": CONTEXT_LENGTH}]})) }))
            .route("/api/show", post(|| async { Json(json!({"model_info": {"general.architecture": "qwen35", "qwen35.context_length": CONTEXT_LENGTH}})) }))
            .route("/v1/models", get(|| async { Json(json!({"data": [{"id": MODEL_NAME, "object": "model", "created": 0, "owned_by": "fixture"}]})) }))
            .route("/v1/chat/completions", post(completion))
            .with_state(schedule_id.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { schedule_id, task }
    }
}

impl Drop for ModelFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn completion(
    State(schedule_id): State<Arc<Mutex<Option<String>>>>,
    Json(request): Json<Value>,
) -> Response {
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
            json!({"role":"assistant", "content":"Packaged scheduler test"}),
            "stop",
        );
    };
    if done {
        return openai_reply(
            &request,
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
        json!({
            "role": "assistant",
            "tool_calls": [{"index": 0, "id": format!("call_{tool}"), "type": "function",
                            "function": {"name": name, "arguments": arguments.to_string()}}],
        }),
        "tool_calls",
    )
}

fn openai_reply(request: &Value, message: Value, finish: &str) -> Response {
    if request["stream"] != true {
        return Json(json!({
            "id": "chatcmpl-fixture", "object": "chat.completion", "created": 0, "model": MODEL_NAME,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70},
        })).into_response();
    }
    let mut body = String::new();
    for (delta, reason) in [(message, None), (json!({}), Some(finish))] {
        let event = json!({
            "id": "chatcmpl-fixture", "object": "chat.completion.chunk", "created": 0, "model": MODEL_NAME,
            "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
        });
        body.push_str(&format!("data: {event}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}
