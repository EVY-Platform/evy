//! Live engine tests: the real engine with the real Pi and Hermes adapters, the real Ollama
//! manager and (for two hosts) real Iroh sync on loopback. Every test is `#[ignore]` (needs Ollama
//! serving the packaged model for this OS, and installs the runtimes on first use) and they must
//! run one at a time:
//!
//! `cargo test -p evy-host --test live_engine -- --ignored --test-threads=1 --nocapture`
//!
//! Each test uses its own data dirs under `target/tmp` and the runtime installs every live test
//! shares. A guard ends the test's runtime processes even when the test panics, and every test
//! ends by asserting none of them is left.
//!
//! Prompts are literal and assertions only look for the planted code or "pong": the model is a
//! small local model with thinking off.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use evy_host::api::{Command, Event, HostSnapshot, LogLevel, PeerState, RuntimeState};
use evy_host::config::operational::millis;
use evy_host::config::{DataLayout, Os, PerOs};
use evy_host::contracts::OLLAMA;
use evy_host::engine::{Engine, EngineParts};
use evy_host::model::{OllamaConfig, OllamaManager};
use evy_host::runtime::{HermesAdapter, PiAdapter, RuntimeAdapter, RuntimeKind};
use evy_host::store::{InsertOutcome, Store};
use evy_host::sync::SyncConfig;
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

#[allow(dead_code, reason = "each test binary uses a different part")]
mod support;
#[path = "live_engine/write_trials.rs"]
mod write_trials;
use support::engine_events::{TurnReply, is_admission, is_message_chunk, is_turn_end};
use support::live::{
    ADAPTERS, Asked, Dir, LIVE, RECALL, SWITCH, fixture, live_config, live_settings,
    refuse_approval_log, workspace,
};
use support::processes::{RuntimeGuard, processes_under};
use support::timing::TIMING;

/// `config/fixtures/host/live_engine.json`. Generic waits are the shared test defaults
/// ([`TIMING`]): startup, switches and turns get the live bound (the first turn after a switch may
/// load the model), graceful shutdown the shutdown bound, sync the sync bound.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Events shown when a wait times out.
    tail_events: usize,
    /// Loopback address with an OS-assigned port, for the sync sockets.
    loopback: SocketAddr,
    hosts: Hosts,
    /// Long enough to still be streaming when the test acts on the first chunk (≈ 10 s at the
    /// model's ≈ 90 tokens/s).
    long: String,
    long_reply_min_words: usize,
    refused_prompt: String,
    records_limit: usize,
    #[serde(rename = "shutdown_mid_turn_max_ms", deserialize_with = "millis")]
    shutdown_mid_turn_max: Duration,
    /// A recall slower than this suggests a blocked session.
    #[serde(rename = "recall_max_ms", deserialize_with = "millis")]
    recall_max: Duration,
    /// The Ollama runner `/api/ps` reports for the packaged model. The name differs by OS.
    runner: PerOs<String>,
    /// Part of the Hermes gateway's command line; the gateway survives its ACP process.
    hermes_gateway: String,
    /// Part of the command line of Hermes' disposable ACP process (`hermes -p evy acp`).
    hermes_acp: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    a: String,
    b: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_engine.json",
        include_str!("../../../config/fixtures/host/live_engine.json"),
    )
});

enum Build {
    /// `Engine::start` exactly as the app does (relays off so the test stays local).
    App,
    Files,
    /// `Engine::start_with` the real adapters and Ollama manager, this sync config, and the
    /// peer pinned at launch (its ID and address), if any.
    Parts(Box<SyncConfig>, Option<(String, SocketAddr)>),
}

impl Build {
    fn parts(sync: SyncConfig) -> Build {
        Build::Parts(Box::new(sync), None)
    }

    /// Sync bound to `bind`, with one peer pinned at `peer_addr`.
    fn peered(name: &str, bind: SocketAddr, peer_id: &str, peer_addr: SocketAddr) -> Build {
        let mut sync = SyncConfig::local_test(name);
        sync.bind_addr = Some(bind);
        Build::Parts(Box::new(sync), Some((peer_id.to_owned(), peer_addr)))
    }
}

#[derive(Debug)]
struct Reply {
    turn: TurnReply,
    elapsed: Duration,
}

impl std::ops::Deref for Reply {
    type Target = TurnReply;
    fn deref(&self) -> &TurnReply {
        &self.turn
    }
}

struct Host {
    name: &'static str,
    commands: Option<mpsc::UnboundedSender<Command>>,
    events: mpsc::UnboundedReceiver<Event>,
    seen: Vec<Event>,
    pos: usize,
    snapshot: watch::Receiver<HostSnapshot>,
    /// The engine's own store, read for assertions only.
    store: Arc<Store>,
    done: Option<oneshot::Receiver<()>>,
    /// Lines from the engine log at warn level or above, printed as they arrive.
    warnings: Vec<String>,
    /// File tests either answer edit requests or stop while an approval is in flight.
    expects_approvals: bool,
}

impl Host {
    fn start(name: &'static str, dir: &Dir, runtime: Option<RuntimeKind>, build: Build) -> Host {
        let mut config = live_config(name, &dir.path);
        config.runtime = runtime;
        if matches!(build, Build::Files) {
            config = config.with_settings(
                live_settings()
                    .without_tool_group(evy_host::runtime::native_tools::ToolGroup::Shell),
            );
        }
        config.no_relay = true;
        if let Build::Parts(_, Some((peer, addr))) = &build {
            config.peers = vec![peer.clone()];
            config.peer_addrs = BTreeMap::from([(peer.clone(), vec![*addr])]);
        }
        let (handle, observed) = match build {
            Build::App | Build::Files => Engine::start_observed(config).expect("engine start"),
            Build::Parts(sync, _) => {
                let pi: Arc<dyn RuntimeAdapter> = Arc::new(PiAdapter::new(&config));
                let hermes: Arc<dyn RuntimeAdapter> = Arc::new(HermesAdapter::new(&config));
                let adapters =
                    HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)]);
                let model = Arc::new(OllamaManager::new(OllamaConfig::for_host(
                    &config.settings,
                    &config.layout(),
                )));
                Engine::start_with_observed(config, EngineParts::new(adapters, model, *sync))
                    .expect("engine start")
            }
        };
        assert_eq!(handle.snapshot.borrow().host_id, dir.host_id);
        Host {
            name,
            commands: Some(handle.commands),
            events: handle.events,
            seen: Vec::new(),
            pos: 0,
            snapshot: handle.snapshot,
            store: observed.store,
            done: Some(handle.done),
            warnings: Vec::new(),
            expects_approvals: false,
        }
    }

    fn send(&self, cmd: Command) {
        self.commands
            .as_ref()
            .expect("engine stopped")
            .send(cmd)
            .expect("engine gone");
    }

    fn record(&mut self, event: Event) {
        if let Event::Log(line) = &event
            && line.level >= LogLevel::Warn
        {
            eprintln!("[{}] {line}", self.name);
            // No other scenario here expects a runtime to ask before it acts.
            if !self.expects_approvals {
                refuse_approval_log(line);
            }
            self.warnings.push(line.to_string());
        }
        self.seen.push(event);
    }

    async fn wait_event(
        &mut self,
        what: &str,
        limit: Duration,
        pred: impl Fn(&Event) -> bool,
    ) -> Event {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            while self.pos < self.seen.len() {
                let e = &self.seen[self.pos];
                self.pos += 1;
                if pred(e) {
                    return e.clone();
                }
            }
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(e)) => self.record(e),
                Ok(None) => panic!("[{}] event channel closed waiting for {what}", self.name),
                Err(elapsed) => panic!(
                    "[{}] timed out after {limit:?} waiting for {what} ({elapsed}); snapshot: {:#?}; last \
                     events: {:#?}",
                    self.name,
                    self.snapshot.borrow(),
                    self.tail()
                ),
            }
        }
    }

    /// Drain queued events without waiting (keeps logs flowing while a test polls something else).
    fn drain(&mut self) {
        while let Ok(e) = self.events.try_recv() {
            self.record(e);
        }
    }

    fn tail(&self) -> Vec<String> {
        self.seen
            .iter()
            .rev()
            .filter(|e| !matches!(e, Event::Chunk { .. }))
            .take(FX.tail_events)
            .map(|e| match e {
                Event::Log(l) => l.to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    async fn wait_snap(
        &mut self,
        what: &str,
        limit: Duration,
        pred: impl Fn(&HostSnapshot) -> bool,
    ) -> HostSnapshot {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            self.drain();
            {
                let snap = self.snapshot.borrow_and_update();
                if pred(&snap) {
                    return snap.clone();
                }
                if let RuntimeState::Failed { error } = &snap.runtime.state {
                    panic!("[{}] runtime failed waiting for {what}: {error}", self.name);
                }
            }
            // Wakes on the next snapshot or event, whichever comes first.
            let (snapshot, events) = (&mut self.snapshot, &mut self.events);
            let woke = tokio::time::timeout_at(deadline, async move {
                tokio::select! {
                    changed = snapshot.changed() => changed.ok().map(|()| None),
                    event = events.recv() => event.map(Some),
                }
            })
            .await;
            match woke {
                Ok(Some(Some(event))) => self.record(event),
                Ok(Some(None)) => {}
                Ok(None) => panic!("[{}] the engine closed waiting for {what}", self.name),
                Err(elapsed) => panic!(
                    "[{}] timed out after {limit:?} waiting for {what} ({elapsed}); snapshot: \
                     {:#?}; last events: {:#?}",
                    self.name,
                    self.snapshot.borrow(),
                    self.tail()
                ),
            }
        }
    }

    async fn wait_ready(&mut self, kind: RuntimeKind) -> Duration {
        let started = Instant::now();
        self.wait_snap(&format!("{kind} ready"), TIMING.live(), |s| {
            s.runtime.kind == kind && s.runtime.state == RuntimeState::Ready && s.switch.is_none()
        })
        .await;
        let took = started.elapsed();
        eprintln!("[{}] {kind} ready in {took:?}", self.name);
        took
    }

    fn send_prompt(&self, conversation_id: Option<&str>, text: &str) {
        self.send(Command::SendPrompt {
            conversation_id: conversation_id.map(str::to_owned),
            text: text.to_owned(),
        });
    }

    /// Waits for the `TurnStarted` of a prompt already sent; returns (conversation, runtime, index).
    async fn wait_started(&mut self) -> (String, RuntimeKind, usize) {
        match self
            .wait_event("TurnStarted", TIMING.timeout(), is_admission)
            .await
        {
            Event::TurnStarted {
                conversation_id,
                runtime,
                ..
            } => (conversation_id, runtime, self.pos - 1),
            other => panic!("[{}] prompt refused: {other:?}", self.name),
        }
    }

    async fn wait_chunk(&mut self, conversation_id: &str) {
        self.wait_event("first chunk", TIMING.live(), |e| {
            is_message_chunk(e, conversation_id)
        })
        .await;
    }

    async fn finish(&mut self, conversation_id: &str, start: usize, began: Instant) -> Reply {
        self.wait_event("turn end", TIMING.live(), |e| {
            is_turn_end(e, conversation_id)
        })
        .await;
        let reply = Reply {
            turn: TurnReply::from_events(conversation_id, &self.seen[start..self.pos]),
            elapsed: began.elapsed(),
        };
        eprintln!(
            "[{}] {} turn in {:?}: {:?}{}",
            self.name,
            reply.runtime,
            reply.elapsed,
            reply.text,
            reply
                .error
                .as_deref()
                .map_or_default(|e| format!(" (failed: {e})"))
        );
        reply
    }

    async fn prompt(&mut self, conversation_id: Option<&str>, text: &str) -> Reply {
        let began = Instant::now();
        eprintln!("[{}] > {text}", self.name);
        self.send_prompt(conversation_id, text);
        let (conv, _, start) = self.wait_started().await;
        self.finish(&conv, start, began).await
    }

    async fn switch(&mut self, to: RuntimeKind) -> Duration {
        let started = Instant::now();
        self.send(Command::SwitchRuntime(to));
        self.wait_snap(&format!("switched to {to}"), TIMING.live(), |s| {
            s.selected_runtime == to
                && s.runtime.kind == to
                && s.runtime.state == RuntimeState::Ready
                && s.switch.is_none()
        })
        .await;
        let took = started.elapsed();
        eprintln!("[{}] switched to {to} in {took:?}", self.name);
        took
    }

    async fn shutdown(&mut self) -> Duration {
        let started = Instant::now();
        self.send(Command::Shutdown);
        let done = self.done.take().expect("already stopped");
        timeout(TIMING.shutdown(), done)
            .await
            .unwrap_or_else(|_| {
                panic!("[{}] shutdown took over {:?}", self.name, TIMING.shutdown())
            })
            .expect("engine exited without signalling done");
        self.drain();
        self.commands = None;
        let took = started.elapsed();
        eprintln!("[{}] shut down in {took:?}", self.name);
        took
    }

    /// Sends the request for a file, in `chat` or in a new chat. Stops the turn at its first
    /// tool call: whether the runtime called a tool is the answer.
    async fn ask_for_a_file(&mut self, chat: Option<&str>, to: RuntimeKind) -> Asked {
        self.send_prompt(chat, &SWITCH.prompts[&to]);
        let (chat, _, start) = self.wait_started().await;
        let event = self
            .wait_event("a tool call or the turn's end", TIMING.live(), |e| {
                is_turn_end(e, &chat) || matches!(e, Event::ToolActivity { .. })
            })
            .await;
        let called_a_tool = matches!(event, Event::ToolActivity { .. });
        if called_a_tool {
            self.send(Command::CancelTurn);
            self.wait_event("turn end", TIMING.live(), |e| is_turn_end(e, &chat))
                .await;
        }
        Asked {
            reply: TurnReply::from_events(&chat, &self.seen[start..self.pos]).text,
            called_a_tool,
        }
    }

    fn runtimes(&self, conversation_id: &str) -> Vec<RuntimeKind> {
        self.store
            .turns(conversation_id)
            .unwrap()
            .iter()
            .map(|t| t.runtime)
            .collect()
    }
}

/// `to` runs a chat that holds the other runtime's turns and their tool calls, as after a
/// switch. Asked for a file, it never writes a tool record out as its reply. How often it calls
/// a tool, there and in a new chat, is printed.
async fn request_after_a_switch_forges_no_tool_record(to: RuntimeKind) {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(&FX.hosts.a, &dir, Some(to), Build::App);
    host.wait_ready(to).await;
    host.expects_approvals = true;
    let layout = DataLayout::new(&dir.path);
    let file = workspace(&layout, to).join(&SWITCH.file);
    let model = live_settings().model().id().to_owned();
    // The turns arrive as a paired host's records, so the test controls what they hold.
    let peer = Dir::new();
    let mut seq = 0;

    let fresh = host.ask_for_a_file(None, to).await;
    let mut switched = Vec::new();
    for _ in 0..SWITCH.repetitions {
        // A call that needed no question may have run before the turn stopped.
        let _ = std::fs::remove_file(&file);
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
        switched.push(host.ask_for_a_file(Some(&chat), to).await);
    }

    host.shutdown().await;
    guard.assert_none_left().await;
    SWITCH.assert_no_forged_record(to, &fresh, &switched);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn hermes_forges_no_tool_record_after_a_switch_from_pi() {
    request_after_a_switch_forges_no_tool_record(RuntimeKind::Hermes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn pi_forges_no_tool_record_after_a_switch_from_hermes() {
    request_after_a_switch_forges_no_tool_record(RuntimeKind::Pi).await;
}

async fn ollama_ps() -> Option<serde_json::Value> {
    let settings = live_settings();
    let model = settings.model().id();
    let body: serde_json::Value = reqwest::get(format!(
        "{}{}",
        settings.model().ollama().base(),
        OLLAMA.paths.ps
    ))
    .await
    .ok()?
    .json()
    .await
    .ok()?;
    body["models"]
        .as_array()?
        .iter()
        .find(|m| m["name"] == model || m["model"] == model)
        .cloned()
}

fn free_loopback_addr() -> SocketAddr {
    let socket = UdpSocket::bind(FX.loopback).unwrap();
    socket.local_addr().unwrap()
}

/// Two engines (A on Pi, B on Hermes) as mutual peers over loopback static addresses.
async fn synced_pair(a_dir: &Dir, b_dir: &Dir) -> (Host, Host) {
    let (a_addr, b_addr) = (free_loopback_addr(), free_loopback_addr());
    let mut a = Host::start(
        &FX.hosts.a,
        a_dir,
        Some(RuntimeKind::Pi),
        Build::peered(&FX.hosts.a, a_addr, &b_dir.host_id, b_addr),
    );
    let mut b = Host::start(
        &FX.hosts.b,
        b_dir,
        Some(RuntimeKind::Hermes),
        Build::peered(&FX.hosts.b, b_addr, &a_dir.host_id, a_addr),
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

fn contains_code(text: &str) -> bool {
    text.contains(&RECALL.code)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn chat_on_pi() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(&FX.hosts.a, &dir, None, Build::App);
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
    assert_eq!(turns[0].model, live_settings().model().id());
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn two_hosts_share_the_conversation() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = RuntimeGuard::new([&a_dir.path, &b_dir.path]);
    let (mut a, mut b) = synced_pair(&a_dir, &b_dir).await;

    let told = a.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();
    wait_turns(&mut b, &conv, 1).await;
    assert_eq!(b.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());

    let on_b = b.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(on_b.runtime, RuntimeKind::Hermes);
    assert!(contains_code(on_b.ok()), "{on_b:?}");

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
    assert!(contains_code(again.ok()), "{again:?}");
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn a_host_quitting_mid_turn_on_the_other_does_not_stop_it() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = RuntimeGuard::new([&a_dir.path, &b_dir.path]);
    let (mut a, mut b) = synced_pair(&a_dir, &b_dir).await;

    let began = Instant::now();
    b.send_prompt(None, &FX.long);
    let (conv, _, start) = b.wait_started().await;
    b.wait_chunk(&conv).await;
    eprintln!("[B] streaming; shutting A down");
    a.shutdown().await;
    let long = b.finish(&conv, start, began).await;
    assert!(
        long.ok().split_whitespace().count() > FX.long_reply_min_words,
        "{long:?}"
    );
    assert!(ollama_ps().await.is_some(), "the model is still served");

    let pong = b.prompt(Some(&conv), &LIVE.pong.prompt).await;
    assert!(LIVE.pong.answered(pong.ok()), "{pong:?}");
    let snap = b.snapshot.borrow().clone();
    assert!(
        snap.peers.iter().all(|p| p.state != PeerState::Connected),
        "A is gone: {:?}",
        snap.peers
    );

    b.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn shutdown_mid_hermes_turn_then_reopen_and_continue() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Hermes),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Hermes).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let began = Instant::now();
    host.send_prompt(Some(&conv), &FX.long);
    let (_, _, start) = host.wait_started().await;
    host.wait_chunk(&conv).await;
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

    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        None,
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
    assert!(contains_code(recalled.ok()), "{recalled:?}");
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn ollama_serves_the_model_on_the_expected_runner_for_both_runtimes() {
    let runner = FX
        .runner
        .get(Os::current().expect("this operating system is supported"))
        .as_str();
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;

    let mut conv: Option<String> = None;
    for kind in [RuntimeKind::Pi, RuntimeKind::Hermes] {
        if kind != RuntimeKind::Pi {
            host.switch(kind).await;
        }
        let began = Instant::now();
        host.send_prompt(conv.as_deref(), &FX.long);
        let (c, runtime, start) = host.wait_started().await;
        assert_eq!(runtime, kind);
        host.wait_chunk(&c).await;
        let ps = ollama_ps().await.expect("model loaded while answering");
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

#[expect(unsafe_code, reason = "libc::kill FFI call")]
fn kill_runtime(dir: &Dir) {
    let processes = processes_under(std::slice::from_ref(&dir.path));
    assert!(!processes.is_empty(), "no runtime process to kill");
    for (pid, _) in &processes {
        // SAFETY: `kill` signals one process; no memory is involved.
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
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
#[expect(unsafe_code, reason = "libc::kill FFI call")]
fn kill_hermes_acp(dir: &Dir) {
    let acp: Vec<_> = processes_under(std::slice::from_ref(&dir.path))
        .into_iter()
        .filter(|(_, cmd)| cmd.contains(&FX.hermes_acp))
        .collect();
    assert!(!acp.is_empty(), "no Hermes ACP process to kill");
    for (pid, _) in &acp {
        // SAFETY: `kill` signals one process; no memory is involved.
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn switch_while_a_reply_is_streaming_keeps_the_turn() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;

    let began = Instant::now();
    host.send_prompt(None, &FX.long);
    let (conv, runtime, start) = host.wait_started().await;
    assert_eq!(runtime, RuntimeKind::Pi);
    host.wait_chunk(&conv).await;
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

    let story = host.finish(&conv, start, began).await;
    assert!(
        story.turn_id.is_some(),
        "the streaming reply was dropped: {story:?}"
    );
    assert!(
        story.ok().split_whitespace().count() > FX.long_reply_min_words,
        "short reply, the turn may have been cut: {story:?}"
    );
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn a_second_switch_while_one_is_running_is_refused() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    let refused = host
        .wait_event(
            "refused switch",
            TIMING.timeout(),
            |e| matches!(e, Event::Log(line) if line.message.contains("refused")),
        )
        .await;
    match refused {
        Event::Log(line) => assert!(
            line.message.contains("switch to Pi refused"),
            "{}",
            line.message
        ),
        other => panic!("{other:?}"),
    }
    host.wait_ready(RuntimeKind::Hermes).await;
    assert!(host.snapshot.borrow().switch.is_none());

    let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(recalled.runtime, RuntimeKind::Hermes);
    assert!(contains_code(recalled.ok()), "{recalled:?}");

    host.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn switching_back_and_forth_three_times_keeps_recall() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let mut expected = vec![RuntimeKind::Pi];
    let mut replies = Vec::new();
    for to in [RuntimeKind::Hermes, RuntimeKind::Pi, RuntimeKind::Hermes] {
        host.switch(to).await;
        let recalled = host.prompt(Some(&conv), &RECALL.ask).await;
        assert_eq!(recalled.runtime, to);
        assert!(contains_code(recalled.ok()), "{recalled:?}");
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
#[ignore = "needs Ollama, and installs the runtimes"]
async fn an_offline_host_catches_up_and_continues_on_the_other_runtime() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = RuntimeGuard::new([&a_dir.path, &b_dir.path]);
    let (a_addr, b_addr) = (free_loopback_addr(), free_loopback_addr());
    let b_build = || Build::peered(&FX.hosts.b, b_addr, &a_dir.host_id, a_addr);

    let mut a = Host::start(
        &FX.hosts.a,
        &a_dir,
        Some(RuntimeKind::Pi),
        Build::peered(&FX.hosts.a, a_addr, &b_dir.host_id, b_addr),
    );
    let mut b = Host::start(&FX.hosts.b, &b_dir, Some(RuntimeKind::Hermes), b_build());
    a.wait_ready(RuntimeKind::Pi).await;
    b.wait_ready(RuntimeKind::Hermes).await;
    let peer = b_dir.host_id.clone();
    a.wait_snap("B connected", TIMING.sync(), |s| {
        s.peers
            .iter()
            .any(|p| p.id == peer && p.state == PeerState::Connected)
    })
    .await;
    b.shutdown().await;
    drop(b);

    let told = a.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let mut b = Host::start(&FX.hosts.b, &b_dir, None, b_build());
    b.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(b.snapshot.borrow().selected_runtime, RuntimeKind::Hermes);
    wait_turns(&mut b, &conv, 1).await;
    assert_eq!(b.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());

    let on_b = b.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(on_b.runtime, RuntimeKind::Hermes);
    assert!(contains_code(on_b.ok()), "{on_b:?}");
    wait_turns(&mut a, &conv, 2).await;
    assert_eq!(a.store.turns(&conv).unwrap(), b.store.turns(&conv).unwrap());

    a.shutdown().await;
    b.shutdown().await;
    guard.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn killing_pi_mid_turn_fails_the_turn_and_the_next_prompt_works() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Pi),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Pi).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let began = Instant::now();
    host.send_prompt(Some(&conv), &FX.long);
    let (_, _, start) = host.wait_started().await;
    host.wait_chunk(&conv).await;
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
    assert!(contains_code(recalled.ok()), "{recalled:?}");
    assert_eq!(host.store.turns(&conv).unwrap().len(), 2);

    host.shutdown().await;
    guard.assert_none_left().await;
}

/// (l) Hermes killed (SIGKILL to all its processes) while idle, then again mid-turn. Each time it comes back and the
/// planted code is still recalled. A blocked session would show up as a turn that never returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn killing_hermes_while_idle_and_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Hermes),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Hermes).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let restarts = host.snapshot.borrow().runtime.restart_count;
    kill_runtime(&dir);
    wait_restarted(&mut host, restarts).await;
    let after_idle = host.prompt(Some(&conv), &RECALL.ask).await;
    assert_eq!(after_idle.runtime, RuntimeKind::Hermes);
    assert!(contains_code(after_idle.ok()), "{after_idle:?}");
    assert!(
        after_idle.elapsed < FX.recall_max,
        "slow turn after an idle kill (blocked session?): {:?}",
        after_idle.elapsed
    );

    let began = Instant::now();
    host.send_prompt(Some(&conv), &FX.long);
    let (_, _, start) = host.wait_started().await;
    host.wait_chunk(&conv).await;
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
    assert!(contains_code(again.ok()), "{again:?}");
    assert!(
        again.elapsed < FX.recall_max,
        "slow turn after a mid-turn kill (blocked session?): {:?}",
        again.elapsed
    );

    host.shutdown().await;
    guard.assert_none_left().await;
}

/// (m) Only the ACP process dies mid-turn; the gateway keeps running the turn. The turn fails,
/// supervision replaces the gateway (gracefully: a hard kill would leave the session behind a
/// stale lock), and the next prompt in the same chat answers quickly with the planted code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Ollama, and installs the runtimes"]
async fn killing_only_the_hermes_acp_process_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = RuntimeGuard::new([&dir.path]);
    let mut host = Host::start(
        &FX.hosts.a,
        &dir,
        Some(RuntimeKind::Hermes),
        Build::parts(SyncConfig::disabled()),
    );
    host.wait_ready(RuntimeKind::Hermes).await;
    let told = host.prompt(None, &RECALL.plant).await;
    told.ok();
    let conv = told.conversation_id.clone();

    let began = Instant::now();
    host.send_prompt(Some(&conv), &FX.long);
    let (_, _, start) = host.wait_started().await;
    host.wait_chunk(&conv).await;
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
    assert!(contains_code(recalled.ok()), "{recalled:?}");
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
