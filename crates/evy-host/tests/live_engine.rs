//! Live engine tests: what happens to a chat when the real Pi and Hermes are stopped, killed or
//! switched, also in the middle of a reply, and when two hosts share it over real Iroh sync on
//! loopback. The model is the scripted one ([`support::scripted_model`]), so no Ollama is needed,
//! and `scripts/pre-push.sh --live` runs them. Every test is `#[ignore]` (it installs the runtimes on first use) and they
//! must run one at a time:
//!
//! `cargo test -p evy-host --test live_engine -- --ignored --test-threads=1 --nocapture`
//!
//! Each test uses its own data dirs under `target/tmp` and the runtime installs every live test
//! shares. A guard ends the test's runtime processes even when the test panics, and every test ends
//! by asserting none of them is left.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::net::{SocketAddr, UdpSocket};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_contracts::parts::Blocked;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Event, PeerState, RuntimeState};
use evy_host::config::timing::millis;
use evy_host::sync::SyncConfig;
use serde::Deserialize;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::processes::{RuntimeGuard, kill};
use evy_test_support::timing::TIMING;
use support::live::{Dir, LIVE, RECALL, assert_steered, fixture};
use support::live_host::{Build, Host, Reply};
use support::scripted_model::{Hold, ModelFixture, Remembers};

/// `config/fixtures/host/live_engine.json`. Generic waits are the shared test defaults
/// ([`TIMING`]): startup, switches and turns get the live bound, graceful shutdown the shutdown
/// bound, sync the sync bound.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Loopback address with an OS-assigned port, for the sync sockets.
    loopback: SocketAddr,
    waiting_prompt: String,
    records_limit: usize,
    /// A recall slower than this suggests a blocked session.
    #[serde(rename = "recall_max_ms", deserialize_with = "millis")]
    recall_max: Duration,
    /// Part of the Hermes gateway's command line; the gateway survives its ACP process.
    hermes_gateway: String,
    /// Part of the command line of Hermes' disposable ACP process (`hermes -p evy acp`).
    hermes_acp: String,
    /// Hermes' profile, relative to the data directory.
    hermes_profile: String,
    /// The status of a tool call that worked.
    finished_call: String,
    /// Lines of the owner's own in the profile's `.env`.
    env_of_mine: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_engine.json",
        include_str!("../../../config/fixtures/host/live_engine.json"),
    )
});

fn free_loopback_addr() -> SocketAddr {
    let socket = UdpSocket::bind(FX.loopback).unwrap();
    socket.local_addr().unwrap()
}

/// Two engines (A on Pi, B on Hermes) as mutual peers over loopback static addresses.
async fn synced_pair(a_dir: &Dir, b_dir: &Dir, model: &ModelFixture) -> (Host, Host) {
    let (a_addr, b_addr) = (free_loopback_addr(), free_loopback_addr());
    let mut a = Host::start(
        &LIVE.hosts.a,
        a_dir,
        Some(RuntimeKind::Pi),
        &model.settings,
        Build::peered(&LIVE.hosts.a, a_addr, &b_dir.host_id, b_addr),
    );
    let mut b = Host::start(
        &LIVE.hosts.b,
        b_dir,
        Some(RuntimeKind::Hermes),
        &model.settings,
        Build::peered(&LIVE.hosts.b, b_addr, &a_dir.host_id, a_addr),
    );
    a.wait_ready(RuntimeKind::Pi).await;
    b.wait_ready(RuntimeKind::Hermes).await;
    for (host, peer) in [(&mut a, &b_dir.host_id), (&mut b, &a_dir.host_id)] {
        let peer = peer.clone();
        let snap = host
            .wait_snap("peer connected", TIMING.sync(), |s| {
                s.peers
                    .iter()
                    .any(|p| p.id == peer && p.state == PeerState::Connected)
            })
            .await;
        eprintln!("[{}] peers: {:?}", host.name, snap.peers);
    }
    (a, b)
}

async fn wait_turns(host: &mut Host, conversation_id: &str, n: usize) {
    let started = Instant::now();
    let conv = conversation_id.to_owned();
    let store = host.store.clone();
    host.wait_snap(&format!("{n} turns in {conv}"), TIMING.sync(), |_| {
        store.turns(&conv).map_or(0, |t| t.len()) >= n
    })
    .await;
    eprintln!(
        "[{}] has {n} turns of {conv} after {:?}",
        host.name,
        started.elapsed()
    );
}

/// An engine on `runtime` (or on the one it last ran on) with no peers, once it is ready.
async fn start_ready(
    dir: &Dir,
    model: &ModelFixture,
    runtime: Option<RuntimeKind>,
    build: Build,
) -> Host {
    let mut host = Host::start(&LIVE.hosts.a, dir, runtime, &model.settings, build);
    let kind = host.snapshot.borrow().selected_runtime;
    host.wait_ready(kind).await;
    host
}

/// One host on the scripted model. The fields drop in this order: the guard ends what the host
/// left running before the data dir goes.
struct Rig {
    host: Host,
    model: ModelFixture,
    hold: Hold,
    guard: RuntimeGuard,
    dir: Dir,
}

impl Rig {
    async fn start(runtime: RuntimeKind) -> Rig {
        Rig::start_as(runtime, Build::parts(SyncConfig::disabled())).await
    }

    async fn start_as(runtime: RuntimeKind, build: Build) -> Rig {
        let dir = Dir::new();
        let guard = RuntimeGuard::new([&dir.path]);
        let (script, hold) = Remembers::new();
        let model = ModelFixture::start(script).await;
        let host = start_ready(&dir, &model, Some(runtime), build).await;
        Rig {
            host,
            model,
            hold,
            guard,
            dir,
        }
    }
}

/// Plants the code in a new chat; returns the chat.
async fn planted(host: &mut Host) -> String {
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    told.turn.conversation_id
}

/// Asks for the planted code: `kind` answers with it, in time.
async fn recalls(host: &mut Host, conversation_id: &str, kind: RuntimeKind) -> Reply {
    let reply = host.prompt(Some(conversation_id), &RECALL.ask).await;
    assert_eq!(reply.runtime, kind);
    assert_eq!(reply.ok().trim(), RECALL.code, "{reply:?}");
    assert!(
        reply.elapsed < FX.recall_max,
        "slow turn (blocked session?): {reply:?}"
    );
    reply
}

/// Hermes calls a tool of EVY's own server in the chat, which works only with the address and the
/// token of this start of the host. Returns the profile's `config.yaml` and `.env`.
async fn calls_evys_tool(host: &mut Host, dir: &Dir, conversation_id: &str) -> [String; 2] {
    let asked = host.prompt(Some(conversation_id), &LIVE.time.prompt).await;
    asked.ok();
    let turns = host.store.turns(conversation_id).unwrap();
    let calls = &turns.last().unwrap().tool_activity;
    let [call] = &calls[..] else {
        panic!("expected one call: {calls:?}");
    };
    assert!(
        (call.title.as_deref()).is_some_and(|title| title.ends_with(&LIVE.time.tool)),
        "{call:?}"
    );
    assert_eq!(call.status.as_deref(), Some(&*FX.finished_call), "{call:?}");
    eprintln!("[{}] {:?}: {:?}", host.name, call.title, call.output);
    let profile = dir.path.join(&FX.hermes_profile);
    ["config.yaml", ".env"].map(|name| std::fs::read_to_string(profile.join(name)).unwrap())
}

/// The turn that ended with `reply` was cut and not recorded: the chat still has `stored` turns.
#[track_caller]
fn assert_cut(host: &Host, conversation_id: &str, reply: &Reply, stored: usize) {
    assert!(
        reply.turn_id.is_none(),
        "the cut turn was recorded: {reply:?}"
    );
    assert_eq!(host.store.turns(conversation_id).unwrap().len(), stored);
}

/// The task whose agent was killed in the middle of the held reply waited, and went on by itself: the
/// chat has it as one turn after its `stored` ones, with what the agent had said and what came after.
async fn goes_on(host: &mut Host, hold: &Hold, held: (String, usize, Instant), stored: usize) {
    let (conversation, start, began) = held;
    hold.release();
    let reply = host.finish(&conversation, start, began).await;
    let turns = host.store.turns(&conversation).unwrap();
    assert_eq!(turns.len(), stored + 1, "{reply:?}");
    let turn = &turns[stored];
    assert_eq!(Some(&turn.id), reply.turn_id.as_ref(), "{reply:?}");
    assert_eq!(turn.user_text, LIVE.held.prompt);
    let said = turn.assistant_text.strip_prefix(LIVE.held.start.trim_end());
    let after = said.expect("what the agent had said is kept").trim();
    assert!(!after.is_empty(), "the task did not go on: {turn:?}");
}

/// Sends the prompt whose reply the model holds, and returns once the reply is shown to be under
/// way: its conversation, the index of its start in [`Host::seen`], and when it was sent.
async fn begin_held_reply(
    host: &mut Host,
    conversation_id: Option<&str>,
    hold: &Hold,
) -> (String, usize, Instant) {
    let began = Instant::now();
    host.send_prompt(conversation_id, &LIVE.held.prompt);
    let (conversation, _, start) = host.wait_started().await;
    host.wait_chunk(&conversation).await;
    assert_eq!(hold.open(), 1, "the model is still replying");
    (conversation, start, began)
}

/// Kills the runtime processes `guard` watches whose command line holds `part` ("" for all).
fn kill_matching(guard: &RuntimeGuard, part: &str) {
    let mut processes = guard.left();
    processes.retain(|(_, cmd)| cmd.contains(part));
    assert!(!processes.is_empty(), "no runtime process {part:?} to kill");
    for (pid, _) in &processes {
        kill(*pid);
    }
    eprintln!("killed {processes:?}");
}

async fn wait_restarted(host: &mut Host, before: u32) {
    host.wait_snap("runtime restarted after a kill", TIMING.live(), |s| {
        s.runtime.restart_count > before
            && s.runtime.state == RuntimeState::Ready
            && s.blocked.is_none()
            && s.switch.is_none()
            && s.active_turn.is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn two_hosts_share_the_conversation() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = RuntimeGuard::new([&a_dir.path, &b_dir.path]);
    let model = ModelFixture::start(Remembers::new().0).await;
    let (mut a, mut b) = synced_pair(&a_dir, &b_dir, &model).await;

    let conv = planted(&mut a).await;
    wait_turns(&mut b, &conv, 1).await;
    assert_eq!(b.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());

    let on_b = b.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(on_b.runtime, RuntimeKind::Hermes);
    assert_eq!(on_b.ok().trim(), RECALL.code, "{on_b:?}");

    wait_turns(&mut a, &conv, 2).await;
    let on_a = a.store.turns(&conv).unwrap();
    assert_eq!(on_a[1].id, on_b.turn_id.clone().unwrap());
    assert_eq!(on_a[1].runtime, RuntimeKind::Hermes);
    let origins: Vec<String> = a
        .store
        .records_after(&b_dir.host_id, 0, FX.records_limit)
        .unwrap()
        .iter()
        .map(|r| r.id.clone())
        .collect();
    assert!(origins.contains(&on_a[1].id), "B's turn has B as origin");

    // A continues after B's turn (its Pi session missed it, so it re-imports).
    let again = a.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(again.ok().trim(), RECALL.code, "{again:?}");
    wait_turns(&mut b, &conv, 3).await;
    assert_eq!(a.store.turns(&conv).unwrap(), b.store.turns(&conv).unwrap());
    assert_eq!(
        a.runtimes(&conv),
        [RuntimeKind::Pi, RuntimeKind::Hermes, RuntimeKind::Pi]
    );

    a.shutdown().await;
    b.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn shutdown_mid_hermes_turn_then_reopen_and_continue() {
    // As the app starts it: only then do the runtimes have EVY's tool server.
    // Dropped in reverse: the host first, the data dir last.
    let Rig {
        dir,
        guard,
        hold,
        model,
        mut host,
    } = Rig::start_as(RuntimeKind::Hermes, Build::App).await;
    let conv = planted(&mut host).await;
    let [config, env] = calls_evys_tool(&mut host, &dir, &conv).await;

    let (_, start, began) = begin_held_reply(&mut host, Some(&conv), &hold).await;
    host.shutdown().await;
    let cut = host.finish(&conv, start, began).await;
    assert_cut(&host, &conv, &cut, 2);
    guard.assert_none_left().await;
    drop(host);
    let env_path = dir.path.join(&FX.hermes_profile).join(".env");
    std::fs::write(&env_path, format!("{}{env}", FX.env_of_mine)).unwrap();

    // The runtime it last ran on, from its own store.
    let mut host = start_ready(&dir, &model, None, Build::App).await;
    assert_eq!(host.snapshot.borrow().runtime.kind, RuntimeKind::Hermes);
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    recalls(&mut host, &conv, RuntimeKind::Hermes).await;
    // The tool server has another port and token, which `config.yaml` only refers to.
    let [config_now, env_now] = calls_evys_tool(&mut host, &dir, &conv).await;
    assert_eq!(config_now, config);
    let evys = (env_now.strip_prefix(&FX.env_of_mine)).expect("my lines stay as they are");
    assert_eq!(evys.lines().count(), env.lines().count());
    for (now, before) in evys.lines().zip(env.lines()) {
        assert_ne!(now, before, "the first start's line is still there");
    }
    assert_eq!(host.runtimes(&conv), [RuntimeKind::Hermes; 4]);

    host.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn switch_while_a_reply_is_streaming_keeps_the_turn() {
    let mut rig = Rig::start(RuntimeKind::Pi).await;
    let host = &mut rig.host;

    let (conv, start, began) = begin_held_reply(host, None, &rig.hold).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", TIMING.timeout(), |s| {
        s.runtime.state == RuntimeState::Draining
    })
    .await;
    host.send_prompt(Some(&conv), &FX.waiting_prompt);
    let to = RuntimeKind::Hermes;
    let snap = host
        .wait_snap("the message waits for the switch", TIMING.timeout(), |s| {
            s.waiting.len() == 1 && s.blocked == Some(Blocked::Switching { to })
        })
        .await;
    let waiting = &snap.waiting[0];
    assert_eq!(
        (&waiting.conversation_id, &waiting.text),
        (&conv, &FX.waiting_prompt)
    );
    host.send(Command::WithdrawWaiting {
        message_id: waiting.message_id.clone(),
    });
    host.wait_snap("the message is withdrawn", TIMING.timeout(), |s| {
        s.waiting.is_empty()
    })
    .await;

    rig.hold.release();
    let story = host.finish(&conv, start, began).await;
    assert!(
        story.turn_id.is_some(),
        "the streaming reply was dropped: {story:?}"
    );
    assert_eq!(story.ok().trim(), LIVE.held.whole(), "the reply was cut");
    assert_eq!(host.store.turns(&conv).unwrap().len(), 1);
    assert_eq!(host.store.turns(&conv).unwrap()[0].runtime, RuntimeKind::Pi);

    host.wait_ready(RuntimeKind::Hermes).await;
    let pong = host.prompt(Some(&conv), &LIVE.pong.prompt).await;
    assert_eq!(pong.runtime, RuntimeKind::Hermes);
    assert!(LIVE.pong.answered(pong.ok()), "{pong:?}");
    assert_eq!(host.runtimes(&conv), [RuntimeKind::Pi, RuntimeKind::Hermes]);

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn switching_back_and_forth_three_times_keeps_recall() {
    let mut rig = Rig::start(RuntimeKind::Pi).await;
    let host = &mut rig.host;
    let conv = planted(host).await;

    let mut expected = vec![RuntimeKind::Pi];
    let mut replies = Vec::new();
    for to in [RuntimeKind::Hermes, RuntimeKind::Pi, RuntimeKind::Hermes] {
        host.switch(to).await;
        let recalled = recalls(host, &conv, to).await;
        expected.push(to);
        replies.push(recalled.turn.text);
    }
    assert_eq!(host.runtimes(&conv), expected);
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns[0].user_text, RECALL.plant);
    assert_eq!(turns[2].assistant_text, replies[1], "the stored Pi reply");

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn killing_pi_mid_turn_pauses_the_task_and_it_goes_on() {
    let mut rig = Rig::start(RuntimeKind::Pi).await;
    let host = &mut rig.host;
    let conv = planted(host).await;

    let held = begin_held_reply(host, Some(&conv), &rig.hold).await;
    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_matching(&rig.guard, "");
    goes_on(host, &rig.hold, held, 1).await;

    wait_restarted(host, restarts).await;
    recalls(host, &conv, RuntimeKind::Pi).await;
    assert_eq!(host.store.turns(&conv).unwrap().len(), 3);

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

/// Hermes killed (SIGKILL to all its processes) while idle, then again mid-turn. Each time it
/// comes back and the planted code is still recalled. A blocked session would show up as a turn
/// that never returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn killing_hermes_while_idle_and_mid_turn_keeps_history() {
    let mut rig = Rig::start(RuntimeKind::Hermes).await;
    let host = &mut rig.host;
    let conv = planted(host).await;

    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_matching(&rig.guard, "");
    wait_restarted(host, restarts).await;
    recalls(host, &conv, RuntimeKind::Hermes).await;

    let held = begin_held_reply(host, Some(&conv), &rig.hold).await;
    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_matching(&rig.guard, "");
    goes_on(host, &rig.hold, held, 2).await;

    wait_restarted(host, restarts).await;
    recalls(host, &conv, RuntimeKind::Hermes).await;

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

/// Only the ACP process dies mid-turn; the gateway keeps running the turn. The task
/// waits, supervision replaces the gateway (gracefully: a hard kill would leave the session behind a
/// stale lock), the task goes on, and the next prompt in the same chat answers
/// quickly with the planted code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn killing_only_the_hermes_acp_process_mid_turn_keeps_history() {
    let mut rig = Rig::start(RuntimeKind::Hermes).await;
    let host = &mut rig.host;
    let conv = planted(host).await;

    let held = begin_held_reply(host, Some(&conv), &rig.hold).await;
    let began = held.2;
    let (restarts, started_at) = {
        let snap = host.snapshot.borrow();
        (snap.runtime.restart_count, snap.runtime.started_at_ms)
    };
    // The gateway keeps running, and keeps running the turn.
    kill_matching(&rig.guard, &FX.hermes_acp);
    let left = rig.guard.left();
    assert!(
        left.iter().any(|(_, cmd)| cmd.contains(&FX.hermes_gateway)),
        "the gateway should still be running: {left:?}"
    );
    goes_on(host, &rig.hold, held, 1).await;

    wait_restarted(host, restarts).await;
    let restarted_at = host.snapshot.borrow().runtime.started_at_ms;
    assert_ne!(restarted_at, started_at, "no new connection");
    eprintln!("restarted {:?} after the kill", began.elapsed());
    recalls(host, &conv, RuntimeKind::Hermes).await;
    assert_eq!(host.runtimes(&conv), [RuntimeKind::Hermes; 3]);

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

/// The correction reaches the task in the middle of its reply: what the model said stays, the
/// reply follows the correction in the same turn, and no text of the agent's bridge appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn a_pi_task_is_steered_mid_reply() {
    let mut rig = Rig::start(RuntimeKind::Pi).await;
    let host = &mut rig.host;
    let (conv, start, began) = begin_held_reply(host, None, &rig.hold).await;

    host.send_prompt(Some(&conv), &LIVE.correction);
    host.wait_event("the task takes the correction", TIMING.live(), |e| {
        matches!(e, Event::PromptSteered { .. })
    })
    .await;
    assert_eq!(rig.hold.open(), 1, "the task was restarted");
    // The snapshot is published after the event.
    host.wait_snap("the line is empty", TIMING.timeout(), |s| {
        s.waiting.is_empty()
    })
    .await;

    rig.hold.release();
    let reply = host.finish(&conv, start, began).await;
    assert_steered(reply.ok());
    assert_eq!(rig.model.messages_for(&LIVE.correction).len(), 1);

    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns.len(), 1, "the correction ran as a turn of its own");
    assert_eq!(turns[0].user_text, LIVE.held.prompt);
    let steering: Vec<&str> = (turns[0].steering.iter())
        .map(|message| message.text.as_str())
        .collect();
    assert_eq!(steering, [&LIVE.correction]);

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}

/// EVY does not steer Hermes: the message waits for the task to end, then runs as its own turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn a_message_sent_during_a_hermes_task_only_queues() {
    let mut rig = Rig::start(RuntimeKind::Hermes).await;
    let host = &mut rig.host;
    let (conv, start, began) = begin_held_reply(host, None, &rig.hold).await;

    host.send_prompt(Some(&conv), &LIVE.correction);
    host.wait_snap("the message is in line", TIMING.timeout(), |s| {
        s.waiting.iter().any(|m| m.text == LIVE.correction)
    })
    .await;
    rig.hold.release();
    let task = host.finish(&conv, start, began).await;
    assert_eq!(task.ok(), LIVE.held.whole());
    let (_, _, start) = host.wait_started().await;
    let next = host.finish(&conv, start, Instant::now()).await;
    assert_eq!(next.ok(), LIVE.other_answer);

    let steered = |e: &Event| matches!(e, Event::PromptSteered { .. });
    assert!(!host.seen.iter().any(steered));
    let turns = host.store.turns(&conv).unwrap();
    let texts: Vec<&str> = turns.iter().map(|turn| turn.user_text.as_str()).collect();
    assert_eq!(texts, [&LIVE.held.prompt, &LIVE.correction]);
    assert!(turns.iter().all(|turn| turn.steering.is_empty()));

    host.shutdown().await;
    rig.guard.assert_none_left().await;
}
