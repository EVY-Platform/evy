//! Live engine tests: what happens to a chat when the real Pi and Hermes are stopped, killed or
//! switched, also in the middle of a reply, and when two hosts share it over real Iroh sync on
//! loopback. The model is the scripted one ([`support::scripted_model`]), so no Ollama is needed,
//! and CI runs them. Every test is `#[ignore]` (it installs the runtimes on first use) and they
//! must run one at a time:
//!
//! `cargo test -p evy-host --test live_engine -- --ignored --test-threads=1 --nocapture`
//!
//! Each test uses its own data dirs under `target/tmp` and the runtime installs every live test
//! shares. A guard ends the test's runtime processes even when the test panics, and every test
//! ends by asserting none of them is left.
//!
//! The model answers a question about an earlier turn only from what the runtime sent it
//! ([`Remembers`]), so a right answer shows that the chat survived. It sends the first part of a
//! long reply and then holds the stream open, so a test that acts on the first chunk acts
//! mid-reply.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::fmt::Write as _;
use std::net::{SocketAddr, UdpSocket};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_host::api::{Command, Event, PeerState, RuntimeState};
use evy_host::config::timing::millis;
use evy_host::runtime_names::RuntimeKind;
use evy_host::sync::SyncConfig;
use serde::Deserialize;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::processes::{RuntimeGuard, kill, processes_under};
use evy_test_support::timing::TIMING;
use support::live::{Dir, LIVE, RECALL, fixture};
use support::live_host::{Build, Host};
use support::scripted_model::{Hold, ModelFixture, Remembers};

/// `config/fixtures/host/live_engine.json`. Generic waits are the shared test defaults
/// ([`TIMING`]): startup, switches and turns get the live bound, graceful shutdown the shutdown
/// bound, sync the sync bound.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Loopback address with an OS-assigned port, for the sync sockets.
    loopback: SocketAddr,
    refused_prompt: String,
    records_limit: usize,
    #[serde(rename = "shutdown_mid_turn_max_ms", deserialize_with = "millis")]
    shutdown_mid_turn_max: Duration,
    /// A recall slower than this suggests a blocked session.
    #[serde(rename = "recall_max_ms", deserialize_with = "millis")]
    recall_max: Duration,
    /// Part of the Hermes gateway's command line; the gateway survives its ACP process.
    hermes_gateway: String,
    /// Part of the command line of Hermes' disposable ACP process (`hermes -p evy acp`).
    hermes_acp: String,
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
async fn start_ready(dir: &Dir, model: &ModelFixture, runtime: Option<RuntimeKind>) -> Host {
    let mut host = Host::start(
        &LIVE.hosts.a,
        dir,
        runtime,
        &model.settings,
        Build::parts(SyncConfig::disabled()),
    );
    let kind = host.snapshot.borrow().selected_runtime;
    host.wait_ready(kind).await;
    host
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

fn kill_runtime(dir: &Dir) {
    let processes = processes_under(std::slice::from_ref(&dir.path));
    assert!(!processes.is_empty(), "no runtime process to kill");
    for (pid, _) in &processes {
        kill(*pid);
    }
    eprintln!("killed {processes:?}");
}

fn runtime_processes(dir: &Dir) -> String {
    let mut text = String::new();
    for (pid, cmd) in processes_under(std::slice::from_ref(&dir.path)) {
        writeln!(text, "{pid}: {cmd}").unwrap();
    }
    text
}

/// Kill only the disposable `hermes -p evy acp` process; the gateway keeps running (and keeps
/// running the turn).
fn kill_hermes_acp(dir: &Dir) {
    let acp: Vec<_> = processes_under(std::slice::from_ref(&dir.path))
        .into_iter()
        .filter(|(_, cmd)| cmd.contains(&FX.hermes_acp))
        .collect();
    assert!(!acp.is_empty(), "no Hermes ACP process to kill");
    for (pid, _) in &acp {
        kill(*pid);
    }
    eprintln!("killed the ACP process(es) {acp:?}");
}

async fn wait_restarted(host: &mut Host, before: u32) {
    host.wait_snap("runtime restarted after a kill", TIMING.live(), |s| {
        s.runtime.restart_count > before
            && s.runtime.state == RuntimeState::Ready
            && s.switch.is_none()
            && s.active_turn.is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn two_hosts_share_the_conversation() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = RuntimeGuard::new([&a_dir.path, &b_dir.path]);
    let model = ModelFixture::start(Remembers::new().0).await;
    let (mut a, mut b) = synced_pair(&a_dir, &b_dir, &model).await;

    let told = a.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();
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
#[ignore = "installs the runtimes"]
async fn shutdown_mid_hermes_turn_then_reopen_and_continue() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let (script, hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Hermes)).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let (_, start, began) = begin_held_reply(&mut host, Some(&conv), &hold).await;
    let took = host.shutdown().await;
    assert!(took < FX.shutdown_mid_turn_max, "shutdown took {took:?}");
    let cut = host.finish(&conv, start, began).await;
    assert!(
        cut.turn_id.is_none(),
        "the cut turn is not recorded: {cut:?}"
    );
    assert_eq!(host.store.turns(&conv).unwrap().len(), 1);
    guard.assert_none_left().await;
    drop(host);

    // The runtime it last ran on, from its own store.
    let mut host = start_ready(&dir, &model, None).await;
    assert_eq!(host.snapshot.borrow().runtime.kind, RuntimeKind::Hermes);
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(recalled.ok().trim(), RECALL.code, "{recalled:?}");
    assert!(
        recalled.elapsed < FX.recall_max,
        "slow turn after reopening (blocked session?): {:?}",
        recalled.elapsed
    );
    assert_eq!(
        host.runtimes(&conv),
        [RuntimeKind::Hermes, RuntimeKind::Hermes]
    );

    host.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn switch_while_a_reply_is_streaming_keeps_the_turn() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let (script, hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Pi)).await;

    let (conv, start, began) = begin_held_reply(&mut host, None, &hold).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", TIMING.timeout(), |s| {
        s.runtime.state == RuntimeState::Draining
    })
    .await;
    host.send_prompt(Some(&conv), &FX.refused_prompt);
    let refused = host
        .wait_event(
            "refused prompt",
            TIMING.timeout(),
            |e| matches!(e, Event::TurnFailed { conversation_id, .. } if conversation_id == &conv),
        )
        .await;
    match refused {
        Event::TurnFailed {
            error, cancelled, ..
        } => {
            assert!(!cancelled, "{error}");
            assert!(
                error.contains("switching to Hermes"),
                "refusal should say why: {error}"
            );
        }
        other => panic!("{other:?}"),
    }

    hold.release();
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
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn switching_back_and_forth_three_times_keeps_recall() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let model = ModelFixture::start(Remembers::new().0).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Pi)).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let mut expected = vec![RuntimeKind::Pi];
    let mut replies = Vec::new();
    for to in [RuntimeKind::Hermes, RuntimeKind::Pi, RuntimeKind::Hermes] {
        host.switch(to).await;
        let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
        assert_eq!(recalled.runtime, to);
        assert_eq!(recalled.ok().trim(), RECALL.code, "{recalled:?}");
        expected.push(to);
        replies.push(recalled.text.clone());
    }
    assert_eq!(host.runtimes(&conv), expected);
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns[0].user_text, RECALL.plant);
    assert_eq!(turns[2].assistant_text, replies[1], "the stored Pi reply");

    host.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn killing_pi_mid_turn_fails_the_turn_and_the_next_prompt_works() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let (script, hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Pi)).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let (_, start, began) = begin_held_reply(&mut host, Some(&conv), &hold).await;
    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_runtime(&dir);
    let cut = host.finish(&conv, start, began).await;
    assert!(
        cut.turn_id.is_none(),
        "the killed turn was recorded: {cut:?}"
    );
    assert!(cut.error.is_some(), "{cut:?}");
    assert_eq!(host.store.turns(&conv).unwrap().len(), 1);

    wait_restarted(&mut host, restarts).await;
    let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(recalled.runtime, RuntimeKind::Pi);
    assert_eq!(recalled.ok().trim(), RECALL.code, "{recalled:?}");
    assert_eq!(host.store.turns(&conv).unwrap().len(), 2);

    host.shutdown().await;
    guard.assert_none_left().await;
}

/// Hermes killed (SIGKILL to all its processes) while idle, then again mid-turn. Each time it comes back and the
/// planted code is still recalled. A blocked session would show up as a turn that never returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn killing_hermes_while_idle_and_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let (script, hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Hermes)).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_runtime(&dir);
    wait_restarted(&mut host, restarts).await;
    let after_idle = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(after_idle.runtime, RuntimeKind::Hermes);
    assert_eq!(after_idle.ok().trim(), RECALL.code, "{after_idle:?}");
    assert!(
        after_idle.elapsed < FX.recall_max,
        "slow turn after an idle kill (blocked session?): {:?}",
        after_idle.elapsed
    );

    let (_, start, began) = begin_held_reply(&mut host, Some(&conv), &hold).await;
    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_runtime(&dir);
    let cut = host.finish(&conv, start, began).await;
    assert!(
        cut.turn_id.is_none(),
        "the killed turn was recorded: {cut:?}"
    );
    assert!(cut.error.is_some(), "{cut:?}");
    let stored = host.store.turns(&conv).unwrap().len();
    assert_eq!(stored, 2, "the killed turn was stored");

    wait_restarted(&mut host, restarts).await;
    let again = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(again.runtime, RuntimeKind::Hermes);
    assert_eq!(again.ok().trim(), RECALL.code, "{again:?}");
    assert!(
        again.elapsed < FX.recall_max,
        "slow turn after a mid-turn kill (blocked session?): {:?}",
        again.elapsed
    );

    host.shutdown().await;
    guard.assert_none_left().await;
}

/// Only the ACP process dies mid-turn; the gateway keeps running the turn. The turn fails,
/// supervision replaces the gateway (gracefully: a hard kill would leave the session behind a
/// stale lock), and the next prompt in the same chat answers quickly with the planted code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn killing_only_the_hermes_acp_process_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let (script, hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    let mut host = start_ready(&dir, &model, Some(RuntimeKind::Hermes)).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let (_, start, began) = begin_held_reply(&mut host, Some(&conv), &hold).await;
    let (restarts, started_at) = {
        let snap = host.snapshot.borrow();
        (snap.runtime.restart_count, snap.runtime.started_at_ms)
    };
    kill_hermes_acp(&dir);
    let after = runtime_processes(&dir);
    assert!(
        after.contains(&FX.hermes_gateway),
        "the gateway should still be running: {after}"
    );
    let cut = host.finish(&conv, start, began).await;
    assert!(cut.turn_id.is_none(), "the cut turn was recorded: {cut:?}");
    assert!(cut.error.is_some(), "{cut:?}");
    assert_eq!(host.store.turns(&conv).unwrap().len(), 1);

    wait_restarted(&mut host, restarts).await;
    let restarted_at = host.snapshot.borrow().runtime.started_at_ms;
    assert_ne!(restarted_at, started_at, "no new connection");
    eprintln!("restarted {:?} after the kill", began.elapsed());
    let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(recalled.runtime, RuntimeKind::Hermes);
    assert_eq!(recalled.ok().trim(), RECALL.code, "{recalled:?}");
    assert!(
        recalled.elapsed < FX.recall_max,
        "slow turn after the ACP process died (blocked session?): {:?}",
        recalled.elapsed
    );
    assert_eq!(
        host.runtimes(&conv),
        [RuntimeKind::Hermes, RuntimeKind::Hermes]
    );

    host.shutdown().await;
    guard.assert_none_left().await;
}
