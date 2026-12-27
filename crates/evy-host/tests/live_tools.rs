//! EVY's tools on the real Pi and Hermes, Pi's context window with a prompt longer than 32,768
//! tokens, and both runtimes' native sessions (imports, restarts and stopped replies:
//! [`sessions`]), with deterministic `OpenAI` responses from a fixture Ollama on an ephemeral
//! loopback port, injected through `EVY_OLLAMA_URL` (ambient Ollama, model and context overrides
//! are ignored).
//! Installs the runtimes on first use; no model or accounts needed. Two tests hold the
//! default Ollama port, to check that nothing goes there: quit Ollama first. Run with
//! `cargo test -p evy-host --test live_tools -- --ignored --nocapture --test-threads=1`.
//!
//! Prompts and scripted model answers live in `config/fixtures/host/live_tools.json`; the
//! fixture model server itself is [`support::scripted_model`]. Waits are the shared test
//! defaults ([`TIMING`]).

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock, Mutex};

use evy_contracts::record::TurnBody;
use evy_contracts::runtime_names::{RuntimeKind, ToolGroup};
use evy_contracts::schedule::{RunState, ScheduleStatus};
use evy_host::acp::TurnOutcome;
use evy_host::api::{Command, Event};
use evy_host::deps::progress::ProgressSink;
use evy_host::engine::{Engine, EngineHandle};
use evy_host::log::{LogLevel, LogSink};
use evy_host::runtime::native_tools;
use evy_host::runtime::pi::PiAdapter;
use evy_host::runtime::{RuntimeAdapter, profiles};
use evy_host::store::Store;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use tokio::time::timeout;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use support::live::{
    Dir, HookRoute, collect_reply, host_config, refuse_approval_log, send_prompt, shut_down,
    wait_until_ready,
};
use support::scripted_model::{self, DefaultPort, ModelFixture, Reply, Script, ToolCall, Turn};

#[path = "live_tools/sessions.rs"]
mod sessions;
#[path = "live_tools/steering.rs"]
mod steering;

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
    browser_prefix: String,
    schedule: Value,
    long_prompt: LongPrompt,
}

/// One prompt longer than 32,768 tokens: a code, filler, then the question.
/// It stays below the packaged window minus Pi's compaction reserve and retained tokens, where
/// Pi would compact instead of sending it whole.
/// Pi counts 3.5 characters as a token and adds the definitions of all its tools, the browser's
/// included, before it caps the reply. So the filler is short words: many tokens, few characters.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LongPrompt {
    plant: String,
    filler: String,
    repeats: usize,
    ask: String,
    code: String,
    more_than_tokens: usize,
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
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn packaged_tools_run_the_same_schedule_after_a_runtime_switch() {
    let default_port = DefaultPort::hold().await;
    let script = Arc::new(ScheduleScript::default());
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new([&dir.path]);
    let config = host_config(
        &FX.host_name,
        &dir.path,
        model.settings.clone(),
        RuntimeKind::Pi,
    );
    let (mut host, observed) = Engine::start_observed(config).unwrap();
    let store = observed.store;
    // The first snapshot already shows the resolved origin and model.
    let expected = model.settings.model();
    assert_eq!(
        host.snapshot.borrow().model.endpoint,
        expected.ollama().base()
    );
    assert_eq!(host.snapshot.borrow().model.model, expected.id());
    wait_until_ready(&mut host, RuntimeKind::Pi).await;
    let base = expected.runtime_base().as_str();
    let pi_models = dir.path.join(&FX.profiles.pi_models);
    let pi_models: Value = serde_json::from_slice(&std::fs::read(pi_models).unwrap()).unwrap();
    assert_eq!(pi_models["providers"]["ollama"]["baseUrl"], base);

    send_prompt(&host, None, &FX.prompts.create);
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
    wait_until_ready(&mut host, RuntimeKind::Hermes).await;
    let hermes = std::fs::read_to_string(dir.path.join(&FX.profiles.hermes_config)).unwrap();
    assert!(hermes.contains(base), "{hermes}");

    send_prompt(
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

    let offered = script.offered.lock().unwrap().clone();
    for kind in RuntimeKind::ALL {
        let group = native_tools::tools(kind, &[ToolGroup::Browser]);
        assert_eq!(
            offered,
            BTreeSet::from([group.into_iter().collect::<BTreeSet<_>>()])
        );
    }

    shut_down(host).await;
    runtimes.assert_none_left().await;
    assert!(model.completions() > 0, "no request reached the fixture");
    default_port.assert_untouched();
}

/// With the packaged settings Pi plans for the window Ollama serves, so a prompt longer than
/// 32,768 tokens reaches the model whole: one request, the prompt as its only message besides
/// the system prompt, nothing compacted or trimmed, and room left for the whole reply.
/// Established from the request Pi actually sent. Fails when `EVY_PI_CONTEXT_LENGTH` sets a
/// window of 32,768 tokens or less (let it through by removing it from the fixture's isolated
/// targets).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Pi; run by scripts/pre-push.sh --live"]
async fn pi_sends_a_prompt_longer_than_32768_tokens_whole() {
    let default_port = DefaultPort::hold().await;
    let b = &FX.long_prompt;
    let script = Arc::new(RecordingScript::default());
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new([&dir.path]);
    let config = host_config(
        &FX.host_name,
        &dir.path,
        model.settings.clone(),
        RuntimeKind::Pi,
    );
    let adapter = PiAdapter::new(&config);
    adapter.prepare(&ProgressSink::discard()).await.unwrap();
    let route = HookRoute::start().await;
    let conn = adapter
        .start(LogSink::discard(), route.endpoint().into())
        .await
        .unwrap()
        .conn;
    let session = route.open(&conn, &adapter.describe().session_cwd).await;
    let prompt = format!("{}\n\n{}\n\n{}", b.plant, b.filler.repeat(b.repeats), b.ask);
    let reply = collect_reply(&conn, &session, &prompt).await;
    conn.shutdown(TIMING.short_timeout()).await;
    adapter.stop().await.unwrap();
    runtimes.assert_none_left().await;
    default_port.assert_untouched();

    // A compaction would have asked the model for a summary first, and a retry asks again.
    let requests = script.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "Pi asked the model {} times",
        requests.len()
    );
    let messages = requests[0]["messages"].as_array().unwrap();
    let conversation: Vec<&Value> = messages
        .iter()
        .filter(|message| message["role"] != "system")
        .collect();
    assert_eq!(
        conversation.len(),
        1,
        "more than the prompt was sent: {:?}",
        conversation.iter().map(|m| &m["role"]).collect::<Vec<_>>()
    );
    let sent = text_of(&conversation[0]["content"]);
    assert!(
        sent == prompt,
        "the prompt Pi sent is not the one it was given"
    );
    let tokens = token_floor(&sent);
    eprintln!(
        "Pi sent {} characters, at least {tokens} tokens",
        sent.len()
    );
    assert!(
        tokens > b.more_than_tokens,
        "the prompt Pi sent counts as {tokens} tokens, not more than {}",
        b.more_than_tokens
    );
    // Pi caps the reply at what its window has left: in a window of 32,768 tokens that is one token.
    let max_output = profiles::pi_budget().max_output;
    assert_eq!(
        requests[0]["max_tokens"].as_u64(),
        Some(max_output),
        "Pi did not leave its whole reply budget"
    );

    assert_eq!(reply.outcome, TurnOutcome::EndTurn);
    assert_eq!(reply.text.trim(), b.code);
    // Pi's own accounting: it counts more than 32,768 tokens, in the window Ollama serves.
    let (used, size) = reply.usage.expect("Pi reports context usage");
    let served = model.settings.model().ollama_context();
    assert_eq!(
        size, served,
        "Pi plans for {size} tokens, Ollama serves {served}"
    );
    assert_eq!(model.settings.model().pi_context(), served);
    assert!(
        used > u64::try_from(b.more_than_tokens).unwrap(),
        "Pi counts only {used} tokens"
    );
}

/// The text of a message, however the runtime splits it.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect(),
        other => panic!("unexpected message content: {other}"),
    }
}

/// The fewest tokens `text` can cost the packaged model. Its tokenizer first splits text into
/// pieces, none of which holds two runs of letters, and encodes each piece as one token or more,
/// so every run of letters costs at least one token.
fn token_floor(text: &str) -> usize {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|run| !run.is_empty())
        .count()
}

#[derive(Default)]
struct RecordingScript {
    requests: Mutex<Vec<Value>>,
}

impl Script for RecordingScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        self.requests.lock().unwrap().push(turn.request.clone());
        Reply::Say(FX.long_prompt.code.clone())
    }
}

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
    offered: Mutex<BTreeSet<BTreeSet<String>>>,
}

impl Script for ScheduleScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        let offered = scripted_model::offered(turn.request);
        if !offered.is_empty() {
            let browser = (offered.into_iter())
                .filter(|tool| tool.starts_with(&FX.browser_prefix))
                .map(str::to_owned)
                .collect();
            self.offered.lock().unwrap().insert(browser);
        }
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
