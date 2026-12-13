//! Live engine tests: the real engine with the real Pi and Hermes adapters, the real Ollama
//! manager and (for two hosts) real Iroh sync on loopback. Every test is `#[ignore]` (needs Docker,
//! the runtime images and Ollama serving `qwen3.5:2b-mlx`) and they must run one at a time:
//!
//! `cargo test -p evy-host --test live_engine -- --ignored --test-threads=1 --nocapture`
//!
//! Each test uses its own data dirs under `target/tmp` (Docker on macOS can bind-mount those, not
//! `$TMPDIR`), so container names never collide. A guard stops and removes the test's containers
//! even when the test panics, and every test ends by asserting none of them is left.
//!
//! Prompts are literal and assertions only look for the planted code or "pong": the model is a
//! 2B model with thinking off.

use std::collections::{BTreeMap, HashMap};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use evy_host::api::{Command, Event, HostSnapshot, LogLevel, PeerState, RuntimeState};
use evy_host::config::operational::millis;
use evy_host::contracts::OLLAMA;
use evy_host::engine::{Engine, EngineHandle, EngineParts};
use evy_host::model::{OllamaConfig, OllamaManager};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{HermesAdapter, PiAdapter, RuntimeAdapter, RuntimeKind};
use evy_host::store::Store;
use evy_host::sync::SyncConfig;
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::engine_events::{TurnReply, is_admission, is_message_chunk, is_turn_end};
use support::live::{
    ADAPTERS, ContainerGuard, Dir, LIVE, RECALL, fixture, live_config, live_settings,
};

/// `config/fixtures/host/live_engine.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Startup (prepare + start, model load) and switches.
    #[serde(rename = "ready_timeout_ms", deserialize_with = "millis")]
    ready_timeout: Duration,
    /// One turn on the local model (generous: the first turn after a switch may load the model).
    #[serde(rename = "turn_timeout_ms", deserialize_with = "millis")]
    turn_timeout: Duration,
    /// Graceful shutdown (cancel, ACP close, `docker stop -t`).
    #[serde(rename = "shutdown_timeout_ms", deserialize_with = "millis")]
    shutdown_timeout: Duration,
    /// Sync between two engines on loopback.
    #[serde(rename = "sync_timeout_ms", deserialize_with = "millis")]
    sync_timeout: Duration,
    /// A prompt's admission or refusal, and a refused switch.
    #[serde(rename = "admission_timeout_ms", deserialize_with = "millis")]
    admission_timeout: Duration,
    /// Store counts refreshed in the snapshot.
    #[serde(rename = "counts_timeout_ms", deserialize_with = "millis")]
    counts_timeout: Duration,
    /// A switch requested mid-turn shows the runtime draining.
    #[serde(rename = "draining_timeout_ms", deserialize_with = "millis")]
    draining_timeout: Duration,
    /// The snapshot's model status catches up with `/api/ps`.
    #[serde(rename = "model_status_timeout_ms", deserialize_with = "millis")]
    model_status_timeout: Duration,
    #[serde(rename = "snapshot_poll_ms", deserialize_with = "millis")]
    snapshot_poll: Duration,
    /// Events shown when a wait times out.
    tail_events: usize,
    /// Loopback address with an OS-assigned port, for the sync sockets.
    loopback: SocketAddr,
    hosts: Hosts,
    /// Long enough to still be streaming when the test acts on the first chunk (≈ 10 s at the
    /// model's ≈ 90 tokens/s).
    long: String,
    /// Fewer words than this means the long reply was cut.
    long_reply_min_words: usize,
    refused_prompt: String,
    /// Records read back when checking a turn's origin.
    records_limit: usize,
    /// Upper bound of a graceful shutdown during a Hermes turn.
    #[serde(rename = "shutdown_mid_turn_max_ms", deserialize_with = "millis")]
    shutdown_mid_turn_max: Duration,
    /// A recall slower than this suggests a blocked session.
    #[serde(rename = "recall_max_ms", deserialize_with = "millis")]
    recall_max: Duration,
    /// The Ollama runner expected in `/api/ps`.
    runner: String,
    /// Command line of the Hermes gateway process, which survives its ACP process.
    hermes_gateway: String,
    scripts: Scripts,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    a: String,
    b: String,
}

/// Shell scripts run with `docker exec <container> sh -c`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scripts {
    /// `pid: cmdline` of every process (the slim Hermes image has no `ps`).
    processes: String,
    /// Kills only the `hermes -p evy acp` process and prints how many it killed. The pattern is
    /// split so the shell's own command line does not match it.
    kill_hermes_acp: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_engine.json",
        include_str!("../../../config/fixtures/host/live_engine.json"),
    )
});

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

/// How the engine is built.
enum Build {
    /// `Engine::start` exactly as the app does (relays off so the test stays local).
    App,
    /// `Engine::start_with` the real adapters and Ollama manager, and this sync config.
    Parts(Box<SyncConfig>),
}

impl Build {
    fn parts(sync: SyncConfig) -> Build {
        Build::Parts(Box::new(sync))
    }
}

/// A turn as the UI saw it, and how long it took from sending the prompt.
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
    store: Arc<Store>,
    done: Option<oneshot::Receiver<()>>,
    /// Lines from the engine log at warn level or above, printed as they arrive.
    warnings: Vec<String>,
}

impl Host {
    fn start(name: &'static str, dir: &Dir, runtime: Option<RuntimeKind>, build: Build) -> Host {
        let mut config = live_config(name, &dir.path);
        config.runtime = runtime;
        config.no_relay = true;
        let handle: EngineHandle = match build {
            Build::App => Engine::start(config).expect("engine start"),
            Build::Parts(sync) => {
                let adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>> = HashMap::from([
                    (
                        RuntimeKind::Pi,
                        Arc::new(PiAdapter::new(&config, &dir.host_id)) as Arc<dyn RuntimeAdapter>,
                    ),
                    (
                        RuntimeKind::Hermes,
                        Arc::new(HermesAdapter::new(&config, &dir.host_id))
                            as Arc<dyn RuntimeAdapter>,
                    ),
                ]);
                let model = Arc::new(OllamaManager::new(OllamaConfig::for_host(
                    &config.settings,
                    &config.layout(),
                )));
                Engine::start_with(config, EngineParts::new(adapters, model, *sync))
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
            store: handle.store,
            done: Some(handle.done),
            warnings: Vec::new(),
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
            self.warnings.push(line.to_string());
        }
        self.seen.push(event);
    }

    /// Next event matching `pred` (from `pos` on), within `limit`.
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
                Err(_) => panic!(
                    "[{}] timed out after {limit:?} waiting for {what}; snapshot: {:#?}; last \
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
        let deadline = Instant::now() + limit;
        loop {
            self.drain();
            {
                let snap = self.snapshot.borrow();
                if pred(&snap) {
                    return snap.clone();
                }
                if let RuntimeState::Failed { error } = &snap.runtime.state {
                    panic!("[{}] runtime failed waiting for {what}: {error}", self.name);
                }
            }
            assert!(
                Instant::now() < deadline,
                "[{}] timed out after {limit:?} waiting for {what}; snapshot: {:#?}; last events: \
                 {:#?}",
                self.name,
                self.snapshot.borrow(),
                self.tail()
            );
            tokio::time::sleep(FX.snapshot_poll).await;
        }
    }

    async fn wait_ready(&mut self, kind: RuntimeKind) -> Duration {
        let started = Instant::now();
        self.wait_snap(&format!("{kind} ready"), FX.ready_timeout, |s| {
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
            .wait_event("TurnStarted", FX.admission_timeout, is_admission)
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

    /// Waits for the first message chunk of `conversation_id`.
    async fn wait_chunk(&mut self, conversation_id: &str) {
        self.wait_event("first chunk", FX.turn_timeout, |e| {
            is_message_chunk(e, conversation_id)
        })
        .await;
    }

    /// Waits for the end of the turn that started at event index `start`.
    async fn finish(&mut self, conversation_id: &str, start: usize, began: Instant) -> Reply {
        self.wait_event("turn end", FX.turn_timeout, |e| {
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
                .map(|e| format!(" (failed: {e})"))
                .unwrap_or_default()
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
        self.wait_snap(&format!("switched to {to}"), FX.ready_timeout, |s| {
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

    /// Graceful shutdown; returns how long it took.
    async fn shutdown(&mut self) -> Duration {
        let started = Instant::now();
        self.send(Command::Shutdown);
        let done = self.done.take().expect("already stopped");
        timeout(FX.shutdown_timeout, done)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "[{}] shutdown took over {:?}",
                    self.name, FX.shutdown_timeout
                )
            })
            .expect("engine exited without signalling done");
        self.drain();
        self.commands = None;
        let took = started.elapsed();
        eprintln!("[{}] shut down in {took:?}", self.name);
        took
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

/// `/api/ps` entry for the model, if loaded.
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

/// A loopback address with a port that was free a moment ago.
fn free_loopback_addr() -> SocketAddr {
    let socket = UdpSocket::bind(FX.loopback).unwrap();
    socket.local_addr().unwrap()
}

/// Two engines (A on Pi, B on Hermes) as mutual peers over loopback static addresses.
async fn synced_pair(a_dir: &Dir, b_dir: &Dir) -> (Host, Host) {
    let (a_addr, b_addr) = (free_loopback_addr(), free_loopback_addr());
    let sync = |name: &str, bind: SocketAddr, peer: &Dir, peer_addr: SocketAddr| {
        let mut s = SyncConfig::local_test(name);
        s.bind_addr = Some(bind);
        s.peers = vec![peer.host_id.clone()];
        s.static_addrs = BTreeMap::from([(peer.host_id.clone(), vec![peer_addr])]);
        s
    };
    let mut a = Host::start(
        &FX.hosts.a,
        a_dir,
        Some(RuntimeKind::Pi),
        Build::parts(sync(&FX.hosts.a, a_addr, b_dir, b_addr)),
    );
    let mut b = Host::start(
        &FX.hosts.b,
        b_dir,
        Some(RuntimeKind::Hermes),
        Build::parts(sync(&FX.hosts.b, b_addr, a_dir, a_addr)),
    );
    a.wait_ready(RuntimeKind::Pi).await;
    b.wait_ready(RuntimeKind::Hermes).await;
    for (host, peer) in [(&mut a, &b_dir.host_id), (&mut b, &a_dir.host_id)] {
        let peer = peer.clone();
        let snap = host
            .wait_snap("peer connected", FX.sync_timeout, |s| {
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
    host.wait_snap(&format!("{n} turns in {conv}"), FX.sync_timeout, |_| {
        store.turns(&conv).map(|t| t.len()).unwrap_or(0) >= n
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

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

/// (a) The app's own `Engine::start`: Pi answers "pong"; a conversation and a turn are stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn chat_on_pi() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
        .wait_snap("counts refreshed", FX.counts_timeout, |s| {
            s.counts.turns == 1
        })
        .await;
    assert!(snap.runtime.last_turn_ms.is_some());

    host.shutdown().await;
    guard.assert_none_left().await;
    assert!(host.warnings.is_empty(), "warnings: {:#?}", host.warnings);
}

/// (c) Two hosts: A (Pi) and B (Hermes) sync over loopback; B recalls a code told to A, and A sees
/// B's turn and continues after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn two_hosts_share_the_conversation() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = ContainerGuard::new(&[&a_dir, &b_dir]);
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

/// (d) A shuts down while B is mid-turn: B finishes and answers again (Ollama stays up).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn a_host_quitting_mid_turn_on_the_other_does_not_stop_it() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = ContainerGuard::new(&[&a_dir, &b_dir]);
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

/// (e) Graceful shutdown during an active Hermes turn, then a new engine on the same data dir
/// continues the same conversation (no blocked session).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn shutdown_mid_hermes_turn_then_reopen_and_continue() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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

    // Reopen: the saved selection is Hermes; the conversation continues.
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

/// (f) While each runtime answers, `/api/ps` reports the model on the `mlx` runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn ollama_serves_the_model_on_mlx_for_both_runtimes() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
        assert_eq!(ps["runner"], FX.runner.as_str(), "{ps}");
        let context = ps["context_length"].as_u64().expect("context_length");
        assert!(context > 0);
        host.finish(&c, start, began).await.ok();
        conv = Some(c);
        let snap = host
            .wait_snap("model status from /api/ps", FX.model_status_timeout, |s| {
                s.model.loaded && s.model.runner.as_deref() == Some(FX.runner.as_str())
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

fn peer_sync(name: &str, bind: SocketAddr, peer_id: &str, peer_addr: SocketAddr) -> SyncConfig {
    let mut sync = SyncConfig::local_test(name);
    sync.bind_addr = Some(bind);
    sync.peers = vec![peer_id.to_owned()];
    sync.static_addrs = BTreeMap::from([(peer_id.to_owned(), vec![peer_addr])]);
    sync
}

fn container(host: &Host) -> String {
    host.snapshot
        .borrow()
        .runtime
        .description
        .as_ref()
        .expect("runtime description")
        .container
        .clone()
}

fn kill_container(name: &str) {
    let docker = Docker::locate(live_settings().docker()).expect("docker");
    let out = std::process::Command::new(docker.binary())
        .args(["kill", name])
        .output()
        .expect("docker kill");
    assert!(
        out.status.success(),
        "docker kill {name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    eprintln!("killed {name}");
}

/// `pid: cmdline` of every process in the container (the slim Hermes image has no `ps`).
fn container_processes(name: &str) -> String {
    let docker = Docker::locate(live_settings().docker()).expect("docker");
    let out = std::process::Command::new(docker.binary())
        .args(["exec", name, "sh", "-c", &FX.scripts.processes])
        .output()
        .expect("docker exec");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Kill only the disposable `hermes -p evy acp` process; the gateway keeps running (and keeps
/// running the turn).
fn kill_hermes_acp(name: &str) {
    let docker = Docker::locate(live_settings().docker()).expect("docker");
    let out = std::process::Command::new(docker.binary())
        .args(["exec", name, "sh", "-c", &FX.scripts.kill_hermes_acp])
        .output()
        .expect("docker exec");
    let killed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert!(
        out.status.success() && killed != "0",
        "killing the ACP process in {name}: killed {killed:?}, {}",
        String::from_utf8_lossy(&out.stderr)
    );
    eprintln!("killed {killed} ACP process(es) in {name}");
}

/// Wait until supervision has replaced a killed runtime.
async fn wait_restarted(host: &mut Host, before: u32) {
    host.wait_snap(
        "runtime restarted after docker kill",
        FX.ready_timeout,
        |s| {
            s.runtime.restart_count > before
                && s.runtime.state == RuntimeState::Ready
                && s.switch.is_none()
                && s.active_turn.is_none()
        },
    )
    .await;
}

/// (g) A switch requested while Pi is streaming waits for that reply to commit, refuses a new
/// prompt, then Hermes answers in the same chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn switch_while_a_reply_is_streaming_keeps_the_turn() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
    host.wait_snap("draining", FX.draining_timeout, |s| {
        s.runtime.state == RuntimeState::Draining
    })
    .await;
    host.send_prompt(Some(&conv), &FX.refused_prompt);
    let refused = host
        .wait_event(
            "refused prompt",
            FX.admission_timeout,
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

/// (h) Two switch requests back to back: the second is refused, the first still completes, and
/// the chat is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn a_second_switch_while_one_is_running_is_refused() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
            FX.admission_timeout,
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

/// (i) Hot-swap continuity: Pi → Hermes → Pi → Hermes, recalling the planted code after every
/// switch; the stored chat keeps the first prompt and Pi's reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn switching_back_and_forth_three_times_keeps_recall() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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

/// (j) B is shut down, A records a turn, B restarts, catches up, and continues on Hermes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn an_offline_host_catches_up_and_continues_on_the_other_runtime() {
    let (a_dir, b_dir) = (Dir::new(), Dir::new());
    let guard = ContainerGuard::new(&[&a_dir, &b_dir]);
    let (a_addr, b_addr) = (free_loopback_addr(), free_loopback_addr());
    let a_sync = peer_sync(&FX.hosts.a, a_addr, &b_dir.host_id, b_addr);
    let b_sync = peer_sync(&FX.hosts.b, b_addr, &a_dir.host_id, a_addr);

    let mut a = Host::start(
        &FX.hosts.a,
        &a_dir,
        Some(RuntimeKind::Pi),
        Build::parts(a_sync),
    );
    let mut b = Host::start(
        &FX.hosts.b,
        &b_dir,
        Some(RuntimeKind::Hermes),
        Build::parts(b_sync.clone()),
    );
    a.wait_ready(RuntimeKind::Pi).await;
    b.wait_ready(RuntimeKind::Hermes).await;
    let peer = b_dir.host_id.clone();
    a.wait_snap("B connected", FX.sync_timeout, |s| {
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

    let mut b = Host::start(&FX.hosts.b, &b_dir, None, Build::parts(b_sync));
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

/// (k) `docker kill` mid-turn on Pi: the turn fails and is not stored, Pi comes back, and the
/// earlier code is still recalled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn killing_pi_mid_turn_fails_the_turn_and_the_next_prompt_works() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
    kill_container(&container(&host));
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

/// (l) `docker kill` Hermes while idle, then again mid-turn. Each time it comes back and the
/// planted code is still recalled. A blocked session would show up as a turn that never returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn killing_hermes_while_idle_and_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
    kill_container(&container(&host));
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
    kill_container(&container(&host));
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
/// supervision replaces the container (gracefully: a hard kill would leave the session behind a
/// stale lock), and the next prompt in the same chat answers quickly with the planted code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker and Ollama"]
async fn killing_only_the_hermes_acp_process_mid_turn_keeps_history() {
    let dir = Dir::new();
    let guard = ContainerGuard::new(&[&dir]);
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
    let name = container(&host);
    let (restarts, started_at) = {
        let snap = host.snapshot.borrow();
        (snap.runtime.restart_count, snap.runtime.started_at_ms)
    };
    eprintln!("processes before:\n{}", container_processes(&name));
    kill_hermes_acp(&name);
    let after = container_processes(&name);
    eprintln!("processes after:\n{after}");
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
