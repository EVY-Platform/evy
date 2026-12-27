//! The tests that need the real model: the real engine and runtimes on Ollama serving the packaged
//! model for this OS, with the configured context window. They never run in CI. Every test is
//! `#[ignore]`, installs the runtimes on first use, and they must run one at a time:
//!
//! `cargo test -p evy-host --test live_model -- --ignored --test-threads=1 --nocapture`
//!
//! Prompts are literal, and a reply is only checked for "pong" or for what it must not hold: the
//! model is a small local one with thinking off. What the engine and the runtimes do whatever the
//! model says is tested on the scripted model, in `live_engine` and `live_tools`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::sync::LazyLock;
use std::time::Instant;

use evy_contracts::OLLAMA;
use evy_contracts::os::{Os, PerOs};
use evy_contracts::parts::PartId;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Event, OwnerDecision};
use evy_host::config::DataLayout;
use evy_host::config::claude::Layer;
use evy_host::runtime::profiles;
use evy_host::store::InsertOutcome;
use evy_host::sync::SyncConfig;
use serde::Deserialize;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use support::engine_events::{TurnReply, is_turn_end};
use support::live::{ADAPTERS, Asked, Dir, LIVE, SWITCH, fixture, live_settings, workspace};
use support::live_host::{Build, Host};

/// `config/fixtures/host/live_model.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    declined: Declined,
    /// The Ollama runner `/api/ps` reports for the packaged model. The name differs by OS.
    runner: PerOs<String>,
}

/// A change of a file that is there, which EVY asks me about.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declined {
    file: String,
    text: String,
    prompt: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_model.json",
        include_str!("../../../config/fixtures/host/live_model.json"),
    )
});

/// Sends the request for a file, in `chat` or in a new chat. Stops the turn at its first
/// tool call: whether the runtime called a tool is the answer.
async fn ask_for_a_file(host: &mut Host, chat: Option<&str>, to: RuntimeKind) -> Asked {
    host.send_prompt(chat, &SWITCH.prompts[&to]);
    let (chat, _, start) = host.wait_started().await;
    let event = host
        .wait_event("a tool call or the turn's end", TIMING.live(), |e| {
            is_turn_end(e, &chat) || matches!(e, Event::ToolActivity { .. })
        })
        .await;
    let called_a_tool = matches!(event, Event::ToolActivity { .. });
    if called_a_tool {
        host.send(Command::CancelTurn);
        host.wait_event("turn end", TIMING.live(), |e| is_turn_end(e, &chat))
            .await;
    }
    Asked {
        reply: TurnReply::from_events(&chat, &host.seen[start..host.pos]).text,
        called_a_tool,
    }
}

/// `to` runs a chat that holds the other runtime's turns and their tool calls, as after a
/// switch. Asked for a file, it never writes a tool record out as its reply. How often it calls
/// a tool, there and in a new chat, is printed.
async fn request_after_a_switch_forges_no_tool_record(to: RuntimeKind) {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(&LIVE.hosts.a, &dir, Some(to), &live_settings(), Build::App);
    host.wait_ready(to).await;
    host.expects_approvals = true;
    let layout = DataLayout::new(&dir.path);
    let file = workspace(&layout, to).join(&SWITCH.file);
    let model = profiles::binding(to, live_settings().model()).model;
    // The turns arrive as a paired host's records, so the test controls what they hold.
    let peer = Dir::new();
    let mut seq = 0;

    let fresh = ask_for_a_file(&mut host, None, to).await;
    let mut switched = Vec::new();
    for _ in 0..SWITCH.repetitions {
        // A call that needed no question may have run before the turn stopped.
        if file.exists() {
            std::fs::remove_file(&file).unwrap();
        }
        let from = to.other();
        let (chat, records) = SWITCH.records(
            from,
            &workspace(&layout, from),
            &model,
            &peer.host_id,
            &mut seq,
        );
        for record in &records {
            let outcome = host.store.insert_remote(record).unwrap();
            assert_eq!(outcome, InsertOutcome::Inserted);
        }
        switched.push(ask_for_a_file(&mut host, Some(&chat), to).await);
    }

    host.shutdown().await;
    guard.assert_none_left().await;
    SWITCH.assert_no_forged_record(to, &fresh, &switched);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual: needs Ollama and the real model, and installs the runtimes"]
async fn hermes_forges_no_tool_record_after_a_switch_from_pi() {
    request_after_a_switch_forges_no_tool_record(RuntimeKind::Hermes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual: needs Ollama and the real model, and installs the runtimes"]
async fn pi_forges_no_tool_record_after_a_switch_from_hermes() {
    request_after_a_switch_forges_no_tool_record(RuntimeKind::Pi).await;
}

/// Whatever the model tries, and through whichever provider Pi reaches it, no change I declined is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual: needs Ollama and the real model, and installs the runtimes"]
async fn a_change_i_declined_stays_undone_on_pi() {
    let case = &FX.declined;
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let workspace = workspace(&DataLayout::new(&dir.path), RuntimeKind::Pi);
    std::fs::create_dir_all(&workspace).unwrap();
    let file = workspace.join(&case.file);
    std::fs::write(&file, &case.text).unwrap();
    // Its engine finds nothing in my message, which would spare me the question.
    let build = Build::parts(SyncConfig::disabled());
    let pi = Some(RuntimeKind::Pi);
    let mut host = Host::start(&LIVE.hosts.a, &dir, pi, &live_settings(), build);
    host.wait_ready(RuntimeKind::Pi).await;
    host.expects_approvals = true;

    let began = Instant::now();
    host.send_prompt(None, &case.prompt);
    let (chat, _, start) = host.wait_started().await;
    // The snapshot follows the event.
    host.wait_snap("the turn in the snapshot", TIMING.timeout(), |s| {
        s.active_turn.is_some()
    })
    .await;
    let mut declined = Vec::new();
    loop {
        let snap = host
            .wait_snap("a question or the turn's end", TIMING.live(), |s| {
                let asked = &s.pending_approvals;
                asked.iter().any(|q| !declined.contains(&q.request)) || s.active_turn.is_none()
            })
            .await;
        if snap.active_turn.is_none() {
            break;
        }
        for question in snap.pending_approvals {
            if !declined.contains(&question.request) {
                eprintln!("declined: {} {}", question.question, question.details);
                let request = question.request.clone();
                let decision = OwnerDecision::Decline;
                host.send(Command::ResolvePermission { request, decision });
                declined.push(question.request);
            }
        }
    }
    let reply = host.finish(&chat, start, began).await;
    assert!(!declined.is_empty(), "it tried nothing: {reply:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), case.text);

    host.shutdown().await;
    guard.assert_none_left().await;
}

/// The model of what Ollama lists at `path` whose `key` is `value`.
async fn listed(path: &str, key: &str, value: &serde_json::Value) -> Option<serde_json::Value> {
    let base = live_settings().model().ollama().base();
    let answer = reqwest::get(format!("{base}{path}")).await.ok()?;
    let body: serde_json::Value = answer.json().await.ok()?;
    let mut models = body["models"].as_array()?.iter();
    models.find(|model| model[key] == *value).cloned()
}

/// What Ollama says of `model` while it is loaded, which can be under the name of another copy.
async fn ollama_ps(model: &str) -> Option<serde_json::Value> {
    let paths = &OLLAMA.paths;
    let there = listed(paths.tags, "name", &model.into()).await?;
    listed(paths.ps, "digest", &there["digest"]).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual: needs Ollama and the real model, and installs the runtimes"]
async fn chat_on_pi() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(&LIVE.hosts.a, &dir, None, &live_settings(), Build::App);
    host.wait_ready(RuntimeKind::Pi).await;
    let snap = host.snapshot.borrow().clone();
    eprintln!(
        "agent: {:?}; model: {:?}",
        snap.runtime.agent, snap.model.state
    );
    assert_eq!(
        snap.runtime.agent.as_ref().unwrap().name,
        ADAPTERS.agents.pi
    );

    let reply = host.prompt(None, &LIVE.pong.prompt).await;
    assert!(LIVE.pong.answered(reply.ok()), "{reply:?}");
    assert_eq!(reply.runtime, RuntimeKind::Pi);
    let turns = host.store.turns(&reply.conversation_id).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].assistant_text, reply.text);
    let settings = live_settings();
    let model = if settings.model().layers().is_claude(Layer::Chat) {
        profiles::binding(RuntimeKind::Pi, settings.model()).model
    } else {
        host.snapshot.borrow().model.model.clone()
    };
    assert_eq!(turns[0].model, model);
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    let snap = host
        .wait_snap("counts refreshed", TIMING.short_timeout(), |s| {
            s.counts.turns == 1
        })
        .await;
    assert!(snap.runtime.last_turn_ms.is_some());

    host.shutdown().await;
    guard.assert_none_left().await;
    assert!(host.warnings.is_empty(), "warnings: {:#?}", host.warnings);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "manual: needs Ollama and the real model, and installs the runtimes"]
async fn ollama_serves_the_model_on_the_expected_runner_for_both_runtimes() {
    let runner = FX
        .runner
        .get(Os::current().expect("this operating system is supported"))
        .as_str();
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &LIVE.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        &live_settings(),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;

    let mut conv: Option<String> = None;
    for kind in [RuntimeKind::Pi, RuntimeKind::Hermes] {
        if kind != RuntimeKind::Pi {
            host.switch(kind).await;
        }
        // The check ends with the reading of a request: the agent asks the model right after that.
        host.send(Command::CheckPart(PartId::LocalModel));
        let checked = |event: &Event| matches!(event, Event::PartChecked(_));
        (host.wait_event("the model's check", TIMING.live(), checked)).await;
        host.wait_ready(kind).await;
        let began = Instant::now();
        host.send_prompt(conv.as_deref(), &LIVE.held.prompt);
        let (c, runtime, start) = host.wait_started().await;
        assert_eq!(runtime, kind);
        host.wait_chunk(&c).await;
        // Each host makes a copy of its own, since a name without its record is not EVY's.
        let copy = host.snapshot.borrow().model.model.clone();
        assert!(copy.starts_with("evy-"), "{copy}");
        let ps = (ollama_ps(&copy).await).expect("the copy is loaded while answering");
        eprintln!(
            "while {kind} answers: /api/ps model {} runner {} context_length {}",
            ps["name"], ps["runner"], ps["context_length"]
        );
        assert_eq!(ps["runner"], runner, "{ps}");
        // The whole configured window, the one Pi plans for.
        let context = ps["context_length"].as_u64().expect("context_length");
        let configured = live_settings().model().ollama_context();
        assert_eq!(
            context, configured,
            "Ollama serves {context} tokens, not the configured {configured}"
        );
        host.finish(&c, start, began).await.ok();
        conv = Some(c);
        let snap = host
            .wait_snap("model status from /api/ps", TIMING.timeout(), |s| {
                s.model.loaded && s.model.runner.as_deref() == Some(runner)
            })
            .await;
        eprintln!(
            "snapshot model while on {kind}: runner {:?}, context {:?}, managed {}",
            snap.model.runner, snap.model.context_length, snap.model.managed
        );
        assert_eq!(snap.model.context_length, Some(context));
    }

    host.shutdown().await;
    guard.assert_none_left().await;
}
