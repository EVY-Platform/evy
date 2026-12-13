//! Packaged Pi/Hermes MCP check with deterministic OpenAI responses from a fixture Ollama on an
//! ephemeral loopback port, injected through `EVY_OLLAMA_URL` (ambient Ollama and model
//! overrides are ignored). Requires Docker; no model, accounts or free port needed.
//! Run with `cargo test -p evy-host --test live_tools -- --ignored --nocapture`.
//!
//! Prompts and scripted model answers live in `config/fixtures/host/live_tools.json`; waits are
//! the shared test defaults ([`TIMING`]).

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use evy_host::api::{Command, Event, LogLevel, RuntimeState};
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::contracts::ACP;
use evy_host::engine::{Engine, EngineHandle};
use evy_host::record::TurnBody;
use evy_host::runtime::RuntimeKind;
use evy_host::schedule::{RunState, ScheduleStatus};
use evy_host::store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{ContainerGuard, Dir};
use support::timing::TIMING;

/// `config/fixtures/host/live_tools.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    host_name: String,
    /// Loopback, port 0: the OS assigns the fixture Ollama's port.
    listener: SocketAddr,
    /// `{addr}` is the assigned listener address.
    origin: String,
    /// `config/env.json` targets cleared from the ambient environment.
    isolated_targets: Vec<String>,
    /// The `config/env.json` target that points EVY at the fixture.
    origin_target: String,
    profiles: Profiles,
    prompts: Prompts,
    answers: Answers,
    blocked_mutation: String,
    tool_status: String,
    tools: Tools,
    schedule: Value,
    ollama: Ollama,
    completion: Completion,
}

/// Managed profile files, relative to the data directory.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profiles {
    pi_models: String,
    hermes_config: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompts {
    create: String,
    run: String,
    task: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    created: String,
    run_queued: String,
    task_result: String,
    /// Reply to anything else (Hermes' background title requests).
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tools {
    create: String,
    run: String,
    pause: String,
    time: String,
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
    models: String,
    completions: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    id: String,
    /// `{tool}` is the called tool.
    tool_call_id: String,
    usage: Value,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/host/live_tools.json"
    ))
    .unwrap()
});

/// The variable `config/env.json` maps to `target`.
fn env_name(target: &str) -> String {
    let env: Value = serde_json::from_str(include_str!("../../../config/env.json")).unwrap();
    env["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variable| variable["target"] == target)
        .and_then(|variable| variable["name"].as_str())
        .unwrap_or_else(|| panic!("config/env.json has no {target} variable"))
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker"]
async fn packaged_tools_run_the_same_schedule_after_a_runtime_switch() {
    let model = ModelFixture::start().await;
    let dir = Dir::new();
    let containers = ContainerGuard::new(&[&dir]);
    let mut config =
        HostConfig::new(&FX.host_name, &dir.path).with_settings(model.settings.clone());
    config.runtime = Some(RuntimeKind::Pi);
    config.no_relay = true;
    let (db, store_settings) = (config.layout().db(), config.settings.engine().store.clone());
    let mut host = Engine::start(config).unwrap();
    // A second connection to the engine's database, for assertions only.
    let store = Store::open(&db, &store_settings).expect("open the store for inspection");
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
    let pi_models = dir.path.join(&FX.profiles.pi_models);
    let pi_models: Value = serde_json::from_slice(&std::fs::read(pi_models).unwrap()).unwrap();
    assert_eq!(pi_models["providers"]["ollama"]["baseUrl"], base);

    prompt(&host, None, &FX.prompts.create);
    let created = wait_turn(&mut host, &store, false).await;
    assert_eq!(created.runtime, RuntimeKind::Pi);
    assert_eq!(created.assistant_text.trim(), FX.answers.created);
    assert_tool(&created, &FX.tools.create);
    let schedules = store.schedules().unwrap();
    assert_eq!(schedules.len(), 1);
    let schedule = &schedules[0];
    assert_eq!(schedule.conversation_id, created.conversation_id);
    assert_eq!(schedule.prompt, FX.prompts.task);
    *model.state.schedule_id.lock().unwrap() = Some(schedule.id.clone());

    host.commands
        .send(Command::SwitchRuntime(RuntimeKind::Hermes))
        .unwrap();
    wait_ready(&mut host, RuntimeKind::Hermes).await;
    let hermes = std::fs::read_to_string(dir.path.join(&FX.profiles.hermes_config)).unwrap();
    assert!(hermes.contains(base), "{hermes}");

    prompt(
        &host,
        Some(created.conversation_id.clone()),
        &FX.prompts.run,
    );
    let queued = wait_turn(&mut host, &store, false).await;
    assert_eq!(queued.runtime, RuntimeKind::Hermes);
    assert_eq!(queued.assistant_text.trim(), FX.answers.run_queued);
    assert_tool(&queued, &FX.tools.run);
    let finished = wait_turn(&mut host, &store, true).await;
    assert_eq!(finished.runtime, RuntimeKind::Hermes);
    assert_eq!(finished.conversation_id, created.conversation_id);
    assert_eq!(finished.user_text, FX.prompts.task);
    assert_eq!(finished.assistant_text.trim(), FX.answers.task_result);
    assert_tool(&finished, &FX.tools.time);
    assert!(finished.tool_activity.iter().any(|call| {
        call.output
            .as_ref()
            .is_some_and(|output| output.to_string().contains(&FX.blocked_mutation))
    }));
    assert_eq!(
        store.schedule(&schedule.id).unwrap().unwrap().status,
        ScheduleStatus::Active
    );

    let occurrence = finished.scheduled.as_ref().unwrap();
    assert_eq!(occurrence.schedule_id, schedule.id);
    let runs = store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].occurrence, *occurrence);
    assert_eq!(
        runs[0].state,
        RunState::Completed {
            turn_id: finished.id
        }
    );

    host.commands.send(Command::Shutdown).unwrap();
    timeout(TIMING.shutdown(), host.done)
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
        TIMING.live(),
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

/// The next turn to finish, as `store` holds it.
async fn wait_turn(host: &mut EngineHandle, store: &Store, scheduled: bool) -> TurnBody {
    let turn = timeout(TIMING.live(), async {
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
                    return store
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
            !line.message.contains(&ACP.methods.request_permission),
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
    assert_eq!(
        call.status.as_deref(),
        Some(FX.tool_status.as_str()),
        "{call:?}"
    );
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
        let listener = tokio::net::TcpListener::bind(FX.listener).await.unwrap();
        let addr = listener.local_addr().unwrap();
        // The real environment, minus anything that could point the runtimes elsewhere.
        let mut env = Environment::from_process();
        for target in &FX.isolated_targets {
            env = env.without(env_name(target));
        }
        let origin = FX.origin.replace("{addr}", &addr.to_string());
        let env = env.with(env_name(&FX.origin_target), origin);
        let settings = Settings::resolve(&env).expect("fixture settings");
        let sentinel = Self::hold_default_port().await;
        let state = Arc::new(FixtureState {
            schedule_id: Mutex::new(None),
            model: settings.model().id().to_owned(),
            context: settings.model().ollama_context(),
            completions: Default::default(),
        });
        let routes = &FX.ollama.routes;
        let router = Router::new()
            .route(&routes.version, get(|| async { Json(json!({"version": FX.ollama.version})) }))
            .route(&routes.tags, get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"models": [{"name": s.model}]})) }))
            .route(&routes.ps, get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"models": [{"name": s.model, "context_length": s.context}]})) }))
            .route(&routes.show, post(|State(s): State<Arc<FixtureState>>| async move {
                let arch = &FX.ollama.architecture;
                Json(json!({"model_info": {"general.architecture": arch, format!("{arch}.context_length"): s.context}}))
            }))
            .route(&routes.models, get(|State(s): State<Arc<FixtureState>>| async move { Json(json!({"data": [{"id": s.model, "object": "model", "created": FX.ollama.created, "owned_by": FX.ollama.owned_by}]})) }))
            .route(&routes.completions, post(completion))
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
        let listener = tokio::net::TcpListener::bind((FX.listener.ip(), port))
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
    let (prompts, answers, tools) = (&FX.prompts, &FX.answers, &FX.tools);
    let (tool, arguments, answer, done) = if prompt.contains(&prompts.create) {
        let mut arguments = FX.schedule.clone();
        arguments["prompt"] = json!(prompts.task);
        (
            &tools.create,
            arguments,
            &answers.created,
            first_result.is_some(),
        )
    } else if prompt.contains(&prompts.run) {
        (
            &tools.run,
            json!({"id": schedule_id.lock().unwrap().as_deref()}),
            &answers.run_queued,
            first_result.is_some(),
        )
    } else if prompt.contains(&prompts.task) {
        if first_result.is_some() {
            (
                &tools.time,
                json!({}),
                &answers.task_result,
                results.next().is_some(),
            )
        } else {
            (
                &tools.pause,
                json!({"id": schedule_id.lock().unwrap().as_deref()}),
                &answers.task_result,
                false,
            )
        }
    } else {
        // Hermes may send its own background title requests to the configured model.
        return openai_reply(
            &request,
            model,
            json!({"role":"assistant", "content": answers.title}),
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
        .find(|name| name.ends_with(tool.as_str()));
    let Some(name) = name else {
        eprintln!("packaged runtime did not advertise {tool}");
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    openai_reply(
        &request,
        model,
        json!({
            "role": "assistant",
            "tool_calls": [{"index": 0, "id": FX.completion.tool_call_id.replace("{tool}", tool), "type": "function",
                            "function": {"name": name, "arguments": arguments.to_string()}}],
        }),
        "tool_calls",
    )
}

fn openai_reply(request: &Value, model: &str, message: Value, finish: &str) -> Response {
    if request["stream"] != true {
        return Json(json!({
            "id": FX.completion.id, "object": "chat.completion", "created": FX.ollama.created, "model": model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": FX.completion.usage,
        }))
        .into_response();
    }
    let mut body = String::new();
    for (delta, reason) in [(message, None), (json!({}), Some(finish))] {
        let event = json!({
            "id": FX.completion.id, "object": "chat.completion.chunk", "created": FX.ollama.created, "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
        });
        body.push_str(&format!("data: {event}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}
