//! Packaged Pi/Hermes MCP check with deterministic OpenAI responses from a fixture Ollama on an
//! ephemeral loopback port, injected through `EVY_OLLAMA_URL` (ambient Ollama and model
//! overrides are ignored). Installs the runtimes on first use; no model, accounts or free port
//! needed.
//! Run with `cargo test -p evy-host --test live_tools -- --ignored --nocapture`.
//!
//! Prompts and scripted model answers live in `config/fixtures/host/live_tools.json`; the
//! fixture model server itself is [`support::scripted_model`]. Waits are the shared test
//! defaults ([`TIMING`]).

use std::sync::{Arc, LazyLock, Mutex};

use evy_host::api::{Command, Event, LogLevel, RuntimeState};
use evy_host::config::HostConfig;
use evy_host::engine::{Engine, EngineHandle};
use evy_host::record::TurnBody;
use evy_host::runtime::RuntimeKind;
use evy_host::schedule::{RunState, ScheduleStatus};
use evy_host::store::Store;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tokio::time::timeout;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{Dir, RuntimeGuard, inspect_store, refuse_approval_log, shared_installs};
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn};
use support::timing::TIMING;

/// `config/fixtures/host/live_tools.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    host_name: String,
    /// The fixture model server, read by [`support::scripted_model`].
    #[serde(rename = "model")]
    _model: IgnoredAny,
    profiles: Profiles,
    prompts: Prompts,
    answers: Answers,
    blocked_mutation: String,
    tool_status: String,
    tools: Tools,
    schedule: Value,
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

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/host/live_tools.json"
    ))
    .unwrap()
});

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn packaged_tools_run_the_same_schedule_after_a_runtime_switch() {
    let script = Arc::new(ScheduleScript::default());
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new(&[&dir]);
    let mut config = shared_installs(
        HostConfig::new(&FX.host_name, &dir.path).with_settings(model.settings.clone()),
    );
    config.runtime = Some(RuntimeKind::Pi);
    config.no_relay = true;
    let inspect = config.clone();
    let mut host = Engine::start(config).unwrap();
    // A second connection to the engine's database, for assertions only.
    let store = inspect_store(&inspect);
    // The first snapshot already shows the resolved origin and model.
    let expected = model.settings.model();
    assert_eq!(
        host.snapshot.borrow().model.endpoint,
        expected.ollama().base()
    );
    assert_eq!(host.snapshot.borrow().model.model, expected.id());
    wait_ready(&mut host, RuntimeKind::Pi).await;
    // Both managed profiles point at the fixture through the resolved runtime URL.
    let base = expected.runtime_base().as_str();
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
    *script.schedule_id.lock().unwrap() = Some(schedule.id.clone());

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
    runtimes.assert_none_left().await;
    assert!(model.completions() > 0, "no request reached the fixture");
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
        // This test's schedule and time tools need no permission question, so a runtime that
        // starts asking before it calls an EVY tool would lose scheduling without any other sign.
        refuse_approval_log(&line);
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

/// The scheduling scenario: create a schedule, run it, and (inside the scheduled turn) try a
/// blocked mutation before reading the time.
#[derive(Default)]
struct ScheduleScript {
    /// The schedule the create prompt made, once the test has read it from the store.
    schedule_id: Mutex<Option<String>>,
}

impl Script for ScheduleScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        let schedule_id = &self.schedule_id;
        let prompt = &turn.prompt;
        let mut results = turn.results.iter();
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
            return Reply::Say(answers.title.clone());
        };
        if done {
            return Reply::Say(answer.clone());
        }
        Reply::Call(vec![ToolCall::new(tool, arguments)])
    }
}
