//! The engine with two fake adapters via `Engine::start_with`.
//!
//! Every test gets its own temp data dir and its own fake-agent state dirs (one per runtime kind),
//! so tests run in parallel. Waits poll events and the snapshot with timeouts; the only sleeps are
//! the few that give an unwanted action time to happen before asserting it did not.
//!
//! Fault injection into the store (a failing `selected_runtime` write) uses a trigger installed
//! through `evy_test_support::faults`.
//!
//! This file is the harness; the tests are in `engine/`, one module for each group.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use evy_host::api::{
    ApprovalKind, ApprovalRisk, ApprovalView, AuditOutcome, AuditView, Command,
    ConversationHistory, ConversationSummary, ConversationTurn, Event, HistoryRequest,
    HostSnapshot, OwnerDecision, PeerState, RevokeOutcome, RuntimeState,
};
use evy_host::config::operational::Operational;
use evy_host::config::timing::millis;
use evy_host::config::{DataLayout, HostConfig, host_id};
use evy_host::contracts::{Denial, MCP, RPC, fill};
use evy_host::engine::scripts::{ClassifierScript, IntentScript, PageScript};
use evy_host::engine::{
    Clock, ClockHand, Engine, EngineHooks, EngineParts, Observed, PermissionRecords,
};
use evy_host::host_rank::HostRank;
use evy_host::model::{ModelManager, NoopModelManager};
use evy_host::record::{
    ConversationBody, Record, RecordKind, ToolActivity, TurnBody, new_id, now_ms,
};
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::endpoints::HookEndpoint;
use evy_host::runtime::fake::{FAKE, FakeAdapter};
use evy_host::runtime_names::{BrowserTarget, RuntimeKind, ToolGroup};
use evy_host::schedule::{Frequency, Recurrence, Schedule};
use evy_host::store::{Store, settings_keys};
use evy_host::sync::SyncConfig;
use evy_host::utc::format_utc_ms;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::faults::{self, Write, WriteFault};
use evy_test_support::processes::alive;
use evy_test_support::timing::TIMING;
use support::engine_events::{TurnReply, is_admission, is_message_chunk, is_turn_end};
use support::integrity;
use support::live::APPROVAL_TEXT;

#[path = "engine/approval_decisions.rs"]
mod approval_decisions;
#[path = "engine/approval_models.rs"]
mod approval_models;
#[path = "engine/approval_records.rs"]
mod approval_records;
#[path = "engine/history.rs"]
mod history;
#[path = "engine/hooks.rs"]
mod hooks;
#[path = "engine/lifecycle.rs"]
mod lifecycle;
#[path = "engine/peers.rs"]
mod peers;
#[path = "engine/schedules.rs"]
mod schedules;
#[path = "engine/switching.rs"]
mod switching;
#[path = "engine/turns.rs"]
mod turns;

const AGENT: &str = env!("CARGO_BIN_EXE_evy-fake-agent");

/// `config/fixtures/host/engine.json`: this file's timing stimuli, layout, prompts and
/// expectations. Generic waits are the shared test defaults ([`TIMING`]).
static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/host/engine.json")).unwrap()
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    model_change: ModelChange,
    /// Recent non-chunk events shown when a wait times out.
    diagnostic_events: usize,
    chunk_delays: ChunkDelays,
    restart_backoff: Backoff,
    layout: Layout,
    hosts: Hosts,
    agent_names: PerRuntime,
    session_prefixes: SessionPrefixes,
    recall: RecallCases,
    prompts: Prompts,
    remote_turn: RemoteTurn,
    schedule: ScheduleData,
    scheduling: Scheduling,
    short_context_tokens: u64,
    invalid_peer_ids: InvalidPeerIds,
    tool_request_id: u64,
    tools: Tools,
    schedule_tools: ScheduleTools,
    history: HistoryData,
    per_host_settings: PerHostSettings,
    approvals: ApprovalData,
    /// Process ids a fake stop says it left running.
    left_running: Vec<u32>,
    rollback: Rollback,
}

fn publish_fake_write(adapter: &FakeAdapter, write: &Value) -> PathBuf {
    let workspace = PathBuf::from(adapter.describe().session_cwd);
    let path = workspace.join(write["arguments"]["path"].as_str().unwrap());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, write["arguments"]["content"].as_str().unwrap()).unwrap();
    path
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvalidPeerIds {
    garbage: String,
    blank: String,
}

/// Turning native tools off and on again over one data folder: the groups each run gives both
/// runtimes, the checks (names in `approvals.calls`) and what the permission store holds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rollback {
    native_tools_on: Vec<ToolGroup>,
    browser_only: Vec<ToolGroup>,
    /// A page whose access grant stays in force.
    kept: String,
    /// A send remembered for access and action and reported, sent again under its grants and
    /// never reported, then its action grant withdrawn.
    sent: String,
    states: RollbackStates,
    /// Recovery events in the audit once the interrupted send is marked unknown.
    recovered_events: usize,
}

/// `operations.state` in the permission store.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackStates {
    /// The send allowed again when the host shuts down.
    interrupted: String,
    /// The same send after every later start.
    recovered: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalData {
    prompt: String,
    held_reply: String,
    changed_content: String,
    short: ShortApprovals,
    /// Checks by name: `tool` and `arguments`.
    calls: BTreeMap<String, Value>,
    /// The result a runtime reports of a listing step, for steps on open pages.
    open_pages: Value,
    /// What the scripted page namer answers for each site (`null`: it fails).
    page_subjects: BTreeMap<String, Option<String>>,
    /// A site the scripted namer never answers for.
    slow_site: String,
    /// Other arguments a runtime might send for a call id it already checked.
    changed_arguments: Value,
    intents: BTreeMap<String, IntentCase>,
    predictions: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortApprovals {
    #[serde(deserialize_with = "millis")]
    approval_timeout_ms: Duration,
    #[serde(deserialize_with = "millis")]
    intent_timeout_ms: Duration,
    #[serde(deserialize_with = "millis")]
    page_subject_timeout_ms: Duration,
    /// Too short to read and hash a file of `tools.max_observed_bytes`.
    #[serde(deserialize_with = "millis")]
    look_wait_ms: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentCase {
    text: String,
    candidates: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelChange {
    /// The documented model override.
    variable: String,
    model: String,
}

/// Fake-agent chunk delays (ms) for turns that must still be streaming at some point.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkDelays {
    drain_race_ms: u64,
    tool_turn_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Backoff {
    attempts: usize,
    #[serde(rename = "delay_ms", deserialize_with = "millis")]
    delay: Duration,
    #[serde(rename = "planned_stop_delay_ms", deserialize_with = "millis")]
    planned_stop_delay: Duration,
}

impl Backoff {
    fn hooks(&self, delay: Duration) -> EngineHooks {
        EngineHooks {
            restart_backoff: Some(vec![delay; self.attempts]),
            ..EngineHooks::default()
        }
    }
}

/// Directory names under each test's temp dir.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    host: String,
    fake_state: PerRuntime,
    other_host: String,
    peers: [String; 3],
    /// `{i}` is the host's index.
    cli_host: String,
    cli_fakes: CliHosts,
    pair_hosts: [String; 2],
    pair_fakes: [String; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CliHosts {
    a: String,
    s: String,
    c: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    a: String,
    b: String,
    c: String,
    s: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerRuntime {
    pi: String,
    hermes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionPrefixes {
    /// Ids the fake agent gives `session/new` sessions.
    native: String,
    /// Ids the engine gives imported sessions.
    imported: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    plant: String,
    ask: String,
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallCases {
    code: Recall,
    pet: Recall,
    /// Told only in a turn the host never committed: the answer is "unknown".
    pin: Recall,
    car: Recall,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompts {
    greeting: String,
    probe: String,
    drain_race: String,
    story: String,
    /// Long enough to still be streaming when the test acts.
    long: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteTurn {
    model: String,
    reply: String,
    duration_ms: i64,
    seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleData {
    title: String,
    prompt: String,
    timezone: String,
}

/// Due times relative to now (ms).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scheduling {
    replicated_due_in_ms: i64,
    interrupted_due_in_ms: i64,
    retry_due_in_ms: i64,
    scheduled_tool_due_in_ms: i64,
    /// Records read per origin when counting run attempts.
    run_page: usize,
    peer_grace: PeerGrace,
    missed: Missed,
}

/// A host whose only peer never connects, with a scaled peer startup grace.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerGrace {
    #[serde(rename = "grace_ms", deserialize_with = "millis")]
    grace: Duration,
    due_in_ms: i64,
    /// Generous bound on how long after the grace the run may start.
    #[serde(rename = "late_by_ms", deserialize_with = "millis")]
    late_by: Duration,
}

/// An hourly schedule whose first occurrence was `hours` hours and `extra_ms` ago.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Missed {
    hour_ms: i64,
    hours: i64,
    extra_ms: i64,
}

/// MCP tool names, as the model calls them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tools {
    time: String,
    create: String,
    update: String,
    list: String,
    pause: String,
    resume: String,
    remove: String,
    run: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleTools {
    weekly: Value,
    weekly_prompt: String,
    weekly_next_due_utc: String,
    missing_id: String,
    vague: Value,
    daily: Value,
    another: Value,
    edited_revision: u64,
    removed_revision: u64,
    statuses: Statuses,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Statuses {
    active: String,
    paused: String,
    removed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryData {
    /// Due time of a one-off schedule, relative to now (ms).
    scheduled_due_in_ms: i64,
    /// Tool calls of a turn synced from a peer.
    tool_activity: Vec<ToolActivity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerHostSettings {
    a: HostTuning,
    b: HostTuning,
    /// More start failures than either host retries.
    failing_starts: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostTuning {
    title_chars: usize,
    restart_attempts: u32,
    #[serde(rename = "restart_delay_ms", deserialize_with = "millis")]
    restart_delay: Duration,
    restart_multiplier: u32,
}

impl HostTuning {
    fn settings(&self) -> evy_host::config::Settings {
        evy_host::config::Settings::defaults_with(|o| {
            o.limits.engine.title_chars = self.title_chars;
            o.timing.engine.restart_delay = self.restart_delay;
            o.timing.engine.restart_multiplier = self.restart_multiplier;
            o.timing.engine.restart_attempts = self.restart_attempts;
        })
        .unwrap()
    }
}

/// The two fake runtimes of one host (state dirs live next to the data dir).
#[derive(Clone)]
struct Fakes {
    pi: Arc<FakeAdapter>,
    hermes: Arc<FakeAdapter>,
}

impl Fakes {
    fn new(root: &Path) -> Fakes {
        Fakes {
            pi: Arc::new(FakeAdapter::new(
                RuntimeKind::Pi,
                root.join(&FX.layout.fake_state.pi),
                AGENT,
            )),
            hermes: Arc::new(FakeAdapter::new(
                RuntimeKind::Hermes,
                root.join(&FX.layout.fake_state.hermes),
                AGENT,
            )),
        }
    }

    fn adapters(&self) -> HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>> {
        let pi: Arc<dyn RuntimeAdapter> = self.pi.clone();
        let hermes: Arc<dyn RuntimeAdapter> = self.hermes.clone();
        HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)])
    }
}

struct HostFixture {
    dir: PathBuf,
    fakes: Fakes,
    _temp: tempfile::TempDir,
}

impl HostFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(&FX.layout.host);
        let fakes = Fakes::new(temp.path());
        Self {
            dir,
            fakes,
            _temp: temp,
        }
    }

    async fn ready(&self) -> Host {
        Host::ready(&self.dir, &self.fakes, Opts::default()).await
    }

    /// [`Self::ready`] on `kind` instead of the default runtime.
    async fn ready_on(&self, kind: RuntimeKind) -> Host {
        let opts = Opts {
            runtime: Some(kind),
            ..Opts::default()
        };
        Host::ready(&self.dir, &self.fakes, opts).await
    }

    fn assert_intact(&self) {
        assert_intact(&self.dir);
    }
}

fn assert_intact(dir: &Path) {
    let layout = DataLayout::new(dir);
    integrity::assert_intact(&layout.db());
    integrity::assert_intact(&layout.permissions_db());
}

struct Opts {
    name: &'static str,
    runtime: Option<RuntimeKind>,
    sync: SyncConfig,
    hooks: EngineHooks,
    model: Arc<dyn ModelManager>,
    /// `--peer` (also what `--peer-addr` allowlists): pinned peers, allowed beside the saved ones.
    peers: Vec<String>,
    peer_addrs: BTreeMap<String, Vec<SocketAddr>>,
    /// Resolved configuration (packaged defaults when `None`).
    settings: Option<evy_host::config::Settings>,
    /// Answers intent extraction (none: the packaged extractor, which proposes nothing).
    intent: Option<IntentScript>,
    /// Names each page's subject: [`scripted_pages`] unless a test brings its own (none: no
    /// namer, so no page is established).
    pages: Option<PageScript>,
    /// Answers the classifier (none: no classifier, so the decision table alone decides).
    classifier: Option<ClassifierScript>,
    /// Load the packaged classifier with the native library from this folder instead.
    packaged_classifier: Option<PathBuf>,
}

impl Opts {
    /// Host `name`, syncing on this machine only.
    fn synced(name: &'static str) -> Opts {
        Opts {
            name,
            sync: SyncConfig::local_test(name),
            ..Opts::default()
        }
    }

    /// The packaged settings as `adjust` changes them.
    fn tuned(adjust: impl FnOnce(&mut Operational)) -> Opts {
        Opts {
            settings: Some(evy_host::config::Settings::defaults_with(adjust).unwrap()),
            ..Opts::default()
        }
    }
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            name: FX.hosts.a.as_str(),
            runtime: None,
            sync: SyncConfig::disabled(),
            hooks: EngineHooks::default(),
            model: Arc::new(NoopModelManager::new()),
            peers: Vec::new(),
            peer_addrs: BTreeMap::new(),
            settings: None,
            intent: None,
            pages: Some(scripted_pages().0),
            classifier: None,
            packaged_classifier: None,
        }
    }
}

struct Host {
    commands: Option<mpsc::UnboundedSender<Command>>,
    events: mpsc::UnboundedReceiver<Event>,
    seen: Vec<Event>,
    /// Index of the next event `wait_event` looks at.
    pos: usize,
    /// Index of the latest `TurnStarted`.
    started_at: usize,
    snapshot: watch::Receiver<HostSnapshot>,
    /// Saved-chat queries, as the UI sends them. `None` once the test drops it.
    history: Option<mpsc::UnboundedSender<HistoryRequest>>,
    /// The engine's own store: reads see its state and writes reach its commit feed.
    store: Arc<Store>,
    done: Option<oneshot::Receiver<()>>,
    observed: Observed,
    /// Moves the engine's clock forward.
    clock: ClockHand,
}

impl Host {
    fn start(dir: &Path, fakes: &Fakes, opts: Opts) -> Host {
        Host::try_start(dir, fakes, opts).expect("engine start")
    }

    fn try_start(dir: &Path, fakes: &Fakes, opts: Opts) -> anyhow::Result<Host> {
        let mut config = HostConfig::new(opts.name, dir, BrowserTarget::idle(dir));
        if let Some(settings) = opts.settings {
            config = config.with_settings(settings);
        }
        config.runtime = opts.runtime;
        config.peers = opts.peers;
        config.peer_addrs = opts.peer_addrs;
        let mut parts = EngineParts::new(fakes.adapters(), opts.model, opts.sync);
        if let Some(script) = opts.intent {
            parts = parts.with_intent_script(script);
        }
        if let Some(script) = opts.pages {
            parts = parts.with_page_script(script);
        }
        if let Some(script) = opts.classifier {
            parts = parts.with_classifier_script(script);
        }
        if let Some(library) = opts.packaged_classifier {
            config.classifier_library = Some(library);
            parts = parts.with_packaged_classifier();
        }
        parts.hooks = opts.hooks;
        let (clock, hand) = Clock::manual();
        parts.clock = clock;
        let (handle, observed) = Engine::start_with_observed(config, parts)?;
        Ok(Host {
            commands: Some(handle.commands),
            events: handle.events,
            seen: Vec::new(),
            pos: 0,
            started_at: 0,
            snapshot: handle.snapshot,
            history: Some(handle.history),
            store: observed.store.clone(),
            observed,
            clock: hand,
            done: Some(handle.done),
        })
    }

    async fn ready(dir: &Path, fakes: &Fakes, opts: Opts) -> Host {
        let kind = opts.runtime.unwrap_or(
            evy_host::config::Settings::defaults()
                .host()
                .runtime_fallback(),
        );
        let mut host = Host::start(dir, fakes, opts);
        host.wait_ready(kind).await;
        host
    }

    /// Moves the engine's clock `ms` forward: what was due within that time is due now.
    fn pass_ms(&self, ms: i64) {
        self.clock
            .advance(Duration::from_millis(u64::try_from(ms).unwrap()));
    }

    fn send(&self, cmd: Command) {
        self.commands
            .as_ref()
            .expect("engine stopped")
            .send(cmd)
            .expect("engine gone");
    }

    async fn pull(&mut self) {
        let event = timeout(TIMING.timeout(), self.events.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "no event within {:?}; seen: {:#?}",
                    TIMING.timeout(),
                    self.tail()
                )
            })
            .expect("event channel closed");
        self.seen.push(event);
    }

    fn tail(&self) -> Vec<&Event> {
        self.seen
            .iter()
            .rev()
            .filter(|e| !matches!(e, Event::Chunk { .. }))
            .take(FX.diagnostic_events)
            .collect()
    }

    /// The next event (from `pos` on) matching `pred`; `pos` moves past it.
    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            while self.pos < self.seen.len() {
                let e = &self.seen[self.pos];
                self.pos += 1;
                if pred(e) {
                    return e.clone();
                }
            }
            self.pull().await;
        }
    }

    /// Waits for a log line containing `needle` anywhere in the event history (`pos` unchanged).
    async fn wait_logged(&mut self, needle: &str) {
        let mut i = 0;
        loop {
            while i < self.seen.len() {
                if let Event::Log(l) = &self.seen[i]
                    && l.message.contains(needle)
                {
                    return;
                }
                i += 1;
            }
            self.pull().await;
        }
    }

    async fn wait_snap(
        &mut self,
        what: &str,
        pred: impl Fn(&HostSnapshot) -> bool,
    ) -> HostSnapshot {
        let mut rx = self.snapshot.clone();
        let waited = timeout(TIMING.timeout(), async {
            rx.wait_for(|s| pred(s)).await.map(|s| s.clone())
        })
        .await;
        match waited {
            Ok(Ok(s)) => s,
            Ok(Err(_)) => panic!("snapshot closed while waiting for {what}"),
            Err(elapsed) => panic!(
                "timed out waiting for {what} ({elapsed}); snapshot: {:#?}; events: {:#?}",
                self.snapshot.borrow(),
                self.tail()
            ),
        }
    }

    async fn wait_ready(&mut self, kind: RuntimeKind) -> HostSnapshot {
        self.wait_snap(&format!("{kind} ready"), |s| {
            s.runtime.kind == kind && s.runtime.state == RuntimeState::Ready && s.switch.is_none()
        })
        .await
    }

    async fn wait_rollback(&mut self) -> HostSnapshot {
        self.wait_snap("rolled back", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
                && s.runtime.kind == RuntimeKind::Pi
                && s.runtime.state == RuntimeState::Ready
        })
        .await
    }

    fn snap(&self) -> HostSnapshot {
        self.snapshot.borrow().clone()
    }

    fn send_prompt(&self, conversation_id: Option<&str>, text: &str) {
        self.send(Command::SendPrompt {
            conversation_id: conversation_id.map(str::to_owned),
            text: text.to_owned(),
        });
    }

    async fn wait_started(&mut self) -> (String, RuntimeKind) {
        let e = self.wait_event(is_admission).await;
        match e {
            Event::TurnStarted {
                conversation_id,
                runtime,
                ..
            } => {
                self.started_at = self.pos - 1;
                (conversation_id, runtime)
            }
            other => panic!("prompt refused: {other:?}"),
        }
    }

    async fn begin(&mut self, conversation_id: Option<&str>, text: &str) -> String {
        self.send_prompt(conversation_id, text);
        self.wait_started().await.0
    }

    async fn finish(&mut self, conversation_id: &str) -> TurnReply {
        let start = self.started_at;
        self.wait_event(|e| is_turn_end(e, conversation_id)).await;
        TurnReply::from_events(conversation_id, &self.seen[start..self.pos])
    }

    async fn prompt(&mut self, conversation_id: Option<&str>, text: &str) -> TurnReply {
        let conv = self.begin(conversation_id, text).await;
        self.finish(&conv).await
    }

    /// Plants the recall code in a new chat.
    async fn plant(&mut self) -> String {
        self.prompt(None, &FX.recall.code.plant)
            .await
            .conversation_id
    }

    async fn refused(&mut self, conversation_id: Option<&str>, text: &str) -> String {
        self.send_prompt(conversation_id, text);
        match self.wait_event(is_admission).await {
            Event::TurnFailed { error, .. } => error,
            other => panic!("prompt was admitted: {other:?}"),
        }
    }

    async fn wait_chunk(&mut self, conversation_id: &str) {
        self.wait_event(|e| is_message_chunk(e, conversation_id))
            .await;
    }

    async fn switch(&mut self, to: RuntimeKind) {
        self.send(Command::SwitchRuntime(to));
        self.wait_snap(&format!("switched to {to}"), |s| {
            s.selected_runtime == to
                && s.runtime.kind == to
                && s.runtime.state == RuntimeState::Ready
                && s.switch.is_none()
        })
        .await;
    }

    async fn wait_done(&mut self) {
        let done = self.done.take().expect("already stopped");
        timeout(TIMING.timeout(), done)
            .await
            .expect("engine did not stop in time")
            .expect("engine exited without signalling done");
        while let Ok(e) = self.events.try_recv() {
            self.seen.push(e);
        }
    }

    async fn shutdown(&mut self) {
        self.send(Command::Shutdown);
        self.wait_done().await;
    }

    /// Host death: drop the command sender without `Shutdown`.
    async fn kill(&mut self) {
        self.commands = None;
        self.wait_done().await;
    }

    /// The runtime selection as stored.
    fn saved_runtime(&self) -> Option<RuntimeKind> {
        let saved = self.store.get_setting(settings_keys::selected_runtime());
        saved.unwrap().map(|kind| kind.parse().unwrap())
    }

    fn turn_ids(&self, conversation_id: &str) -> Vec<String> {
        self.store.turn_ids(conversation_id).unwrap()
    }

    fn ask(&self, request: HistoryRequest) {
        self.history
            .as_ref()
            .expect("history sender dropped")
            .send(request)
            .expect("history worker gone");
    }

    fn ask_list(&self) -> Answer<Vec<ConversationSummary>> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::List { reply });
        answer
    }

    fn ask_open(&self, conversation_id: &str) -> Answer<ConversationHistory> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::Open {
            conversation_id: conversation_id.to_owned(),
            reply,
        });
        answer
    }

    fn ask_permissions(&self) -> Answer<Vec<AuditView>> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::Permissions { reply });
        answer
    }

    /// The permission history, newest first.
    async fn permissions(&self) -> Vec<AuditView> {
        answered("the permission history", self.ask_permissions())
            .await
            .expect("the history worker dropped the reply")
            .expect("the permission history failed")
    }

    async fn list(&self) -> Vec<ConversationSummary> {
        answered("the chat list", self.ask_list())
            .await
            .expect("the history worker dropped the reply")
            .expect("the chat list failed")
    }

    async fn open(&self, conversation_id: &str) -> ConversationHistory {
        answered(
            &format!("chat {conversation_id}"),
            self.ask_open(conversation_id),
        )
        .await
        .expect("the history worker dropped the reply")
        .expect("opening the chat failed")
    }

    fn saved_turns(&self, conversation_id: &str) -> Vec<ConversationTurn> {
        self.store
            .turn_rows(conversation_id)
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// Calls an EVY tool over MCP with `runtime`'s credential, as the runtime does. Returns
    /// the tool's JSON result, or the error text the model would read.
    async fn call_tool(
        &self,
        runtime: RuntimeKind,
        name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let (url, authorization) = &self.observed.tool_endpoints[&runtime];
        let call = json!({
            "jsonrpc": RPC.jsonrpc,
            "id": FX.tool_request_id,
            "method": MCP.methods.tools_call,
            "params": {"name": name, "arguments": arguments},
        });
        let response = reqwest::Client::new()
            .post(url)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(&call)
            .send()
            .await
            .expect("tool server reachable");
        let response: Value = response.json().await.expect("JSON-RPC response");
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no tool result in {response}"));
        if result["isError"] == true {
            Err(text.to_owned())
        } else {
            Ok(serde_json::from_str(text).expect("tool results are JSON"))
        }
    }

    /// Sends `body` on the private permission route with the running launch's hook token, as
    /// its runtime's hook does. Returns the status and the JSON answer (`Null` when there is
    /// none).
    async fn ask_hook(&self, body: &Value) -> (u16, Value) {
        let hook = (self.observed.hook.current()).expect("a launch holds a token");
        (evy_host::runtime::fake::hook_post(&hook, body).await).expect("permission route reachable")
    }

    fn row(&self, conversation_id: &str, kind: RuntimeKind) -> evy_host::store::RuntimeSession {
        self.store
            .runtime_session(conversation_id, kind)
            .unwrap()
            .expect("no runtime session row")
    }
}

type Answer<T> = oneshot::Receiver<Result<T, String>>;

/// The query's answer (`Err` if the engine dropped its reply). Panics if none comes in time.
async fn answered<T>(
    what: &str,
    answer: Answer<T>,
) -> Result<Result<T, String>, oneshot::error::RecvError> {
    timeout(TIMING.timeout(), answer)
        .await
        .unwrap_or_else(|_| panic!("no answer for {what} within {:?}", TIMING.timeout()))
}

/// A gate that holds every read until the test releases it, one read per message.
struct Gate {
    release: std::sync::mpsc::Sender<()>,
    arrived: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
    gate: evy_host::engine::Gate,
}

impl Gate {
    fn new() -> Gate {
        let (release, held) = std::sync::mpsc::channel();
        let (arrived, arrivals) = mpsc::unbounded_channel();
        Gate {
            release,
            arrived: tokio::sync::Mutex::new(arrivals),
            gate: evy_host::engine::Gate {
                arrived,
                release: Arc::new(Mutex::new(held)),
            },
        }
    }

    fn hooks(&self) -> EngineHooks {
        EngineHooks {
            history_gate: Some(self.gate.clone()),
            ..EngineHooks::default()
        }
    }

    /// Waits until the next read is held at the gate.
    async fn wait_held(&self) {
        timeout(TIMING.timeout(), self.arrived.lock().await.recv())
            .await
            .expect("no history read reached the gate")
            .expect("the engine dropped the gate");
    }

    fn release_one(&self) {
        self.release.send(()).expect("the engine dropped the gate");
    }
}

fn key_id(dir: &Path) -> String {
    host_id(&DataLayout::new(dir).load_or_create_secret_key().unwrap())
}

fn read_sync_addrs(dir: &Path) -> Vec<SocketAddr> {
    let text = std::fs::read_to_string(DataLayout::new(dir).sync_addr()).expect("sync.addr");
    let addrs: Vec<SocketAddr> = text.lines().map(|l| l.parse().unwrap()).collect();
    assert!(!addrs.is_empty(), "no sync address in {}", dir.display());
    addrs
}

/// The stopped host no longer holds its data dir. Tests share one process: a child that another
/// test is spawning at this instant inherits the lock file until it execs, so allow a moment.
async fn lock_released(dir: &Path, what: &str) {
    wait_until(what, || DataLayout::new(dir).lock().is_ok()).await;
}

async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + TIMING.timeout();
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(TIMING.poll()).await;
    }
}

fn remote_turn(
    conversation_id: &str,
    user: &str,
    assistant: &str,
    completed_at_ms: i64,
) -> TurnBody {
    TurnBody {
        id: new_id(),
        conversation_id: conversation_id.to_owned(),
        parent_turn_id: None,
        runtime: RuntimeKind::Hermes,
        model: FX.remote_turn.model.clone(),
        user_text: user.into(),
        assistant_text: assistant.into(),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: completed_at_ms - FX.remote_turn.duration_ms,
        completed_at_ms,
    }
}

fn ids(turns: &[evy_host::runtime::HistoryTurn]) -> Vec<String> {
    turns.iter().map(|t| t.turn_id.clone()).collect()
}

fn insert_peer_turn(host: &Host, origin: &str, turn: &TurnBody) {
    let outcome = host
        .store
        .insert_remote(&Record {
            id: turn.id.clone(),
            origin: origin.to_owned(),
            seq: FX.remote_turn.seq,
            kind: RecordKind::Turn,
            body: serde_json::to_value(turn).unwrap(),
        })
        .unwrap();
    assert_eq!(outcome, evy_host::store::InsertOutcome::Inserted);
}

/// Two engines on loopback. B has the lower ID, so B dials A at A's `sync.addr`.
async fn synced_pair(
    tmp: &Path,
    rank_a: Option<HostRank>,
    rank_b: Option<HostRank>,
) -> (Host, Host, Fakes, Fakes, PathBuf, PathBuf) {
    let [host_1, host_2] = &FX.layout.pair_hosts;
    let (mut dir_a, mut dir_b) = (tmp.join(host_1), tmp.join(host_2));
    if key_id(&dir_b) > key_id(&dir_a) {
        std::mem::swap(&mut dir_a, &mut dir_b);
    }
    let (id_a, id_b) = (key_id(&dir_a), key_id(&dir_b));
    assert!(id_b < id_a);
    let [fake_a, fake_b] = &FX.layout.pair_fakes;
    let (fakes_a, fakes_b) = (Fakes::new(&tmp.join(fake_a)), Fakes::new(&tmp.join(fake_b)));

    let a = Host::ready(
        &dir_a,
        &fakes_a,
        Opts {
            peers: vec![id_b.clone()],
            hooks: EngineHooks {
                host_rank: rank_a,
                ..EngineHooks::default()
            },
            ..Opts::synced(&FX.hosts.a)
        },
    )
    .await;
    let addrs = read_sync_addrs(&dir_a);

    let mut b = Host::ready(
        &dir_b,
        &fakes_b,
        Opts {
            runtime: Some(RuntimeKind::Hermes),
            peers: vec![id_a.clone()],
            peer_addrs: BTreeMap::from([(id_a.clone(), addrs)]),
            hooks: EngineHooks {
                host_rank: rank_b,
                ..EngineHooks::default()
            },
            ..Opts::synced(&FX.hosts.b)
        },
    )
    .await;
    b.wait_snap("B connected to A", |s| {
        s.peers
            .iter()
            .any(|p| p.id == id_a && p.state == PeerState::Connected)
    })
    .await;
    (a, b, fakes_a, fakes_b, dir_a, dir_b)
}

fn schedule_for(host: &Host, frequency: Frequency, baseline: i64, due: i64) -> Schedule {
    schedule_in(host, &new_id(), frequency, baseline, due)
}

fn schedule_in(
    host: &Host,
    conversation_id: &str,
    frequency: Frequency,
    baseline: i64,
    due: i64,
) -> Schedule {
    host.store
        .create_schedule(
            &host.snap().host_id,
            &ConversationBody {
                id: conversation_id.to_owned(),
                title: FX.schedule.title.clone(),
                created_at_ms: baseline,
            },
            Recurrence {
                frequency,
                start_local: format_utc_ms(due).trim_end_matches('Z').into(),
                timezone: FX.schedule.timezone.clone(),
            },
            &FX.schedule.prompt,
            baseline,
        )
        .unwrap()
}

async fn scheduled_turn(host: &mut Host) -> Schedule {
    let now = now_ms();
    let due = now + FX.scheduling.scheduled_tool_due_in_ms;
    let schedule = schedule_for(host, Frequency::Once, now, due);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    host.wait_event(|e| {
        matches!(
            e,
            Event::TurnStarted {
                scheduled: true,
                ..
            }
        )
    })
    .await;
    schedule
}

/// `config/fixtures/host/tools.json`: the bodies a runtime's hook sends on the permission route.
static WIRE: LazyLock<Value> = LazyLock::new(|| {
    let tools: Value =
        serde_json::from_str(include_str!("../../../config/fixtures/host/tools.json")).unwrap();
    tools["permissions"].clone()
});

/// How much of a browser step's result the host asks a runtime to report:
/// `config/limits.json`'s `tools.max_result_bytes`.
fn wanted_result() -> Value {
    LIMITS["tools"]["max_result_bytes"].clone()
}

static LIMITS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../../config/limits.json")).unwrap());

fn reason(name: &str) -> &'static str {
    (Denial::ALL.into_iter())
        .map(Denial::as_str)
        .find(|word| *word == name)
        .unwrap()
}

fn call(name: &str) -> &'static Value {
    &FX.approvals.calls[name]
}

fn allowed(reply: &Value) -> bool {
    reply["decision"] == WIRE["replies"]["allow"]["decision"]
}

/// Denied for the reason word `why`, with the text the hook shows the model for it.
fn denied(reply: &Value, why: &str) -> bool {
    reply["decision"] == WIRE["replies"]["deny"]["decision"]
        && reply["reason"] == evy_host::contracts::denial(why)
}

#[derive(Clone)]
struct Hook {
    endpoint: HookEndpoint,
    session: String,
}

impl Hook {
    /// The JSON answer; `None` when the route was unreachable or did not answer 200.
    async fn send(&self, body: Value) -> Option<Value> {
        let sent = evy_host::runtime::fake::hook_post(&self.endpoint, &body);
        let (status, answer) = sent.await.ok()?;
        (status == 200).then_some(answer)
    }

    fn check_body(&self, call_id: &str, call: &Value) -> Value {
        json!({
            "verb": WIRE["check"]["verb"],
            "session_id": self.session,
            "tool_call_id": call_id,
            "tool": call["tool"],
            "arguments": call["arguments"],
        })
    }

    async fn check(&self, call_id: &str, call: &Value) -> Value {
        self.send(self.check_body(call_id, call))
            .await
            .expect("check answered")
    }

    /// Checks in the background, for a call that waits on the owner.
    fn ask(&self, call_id: &str, call: &Value) -> tokio::task::JoinHandle<Option<Value>> {
        let (hook, body) = (self.clone(), self.check_body(call_id, call));
        tokio::spawn(async move { hook.send(body).await })
    }

    /// Reports the allowed call `allow` completed; `Some` when the engine recorded it.
    async fn report(&self, allow: &Value) -> Option<Value> {
        self.report_with(allow, &WIRE["report"]["outcome"], None)
            .await
    }

    async fn report_with(
        &self,
        allow: &Value,
        outcome: &Value,
        result: Option<&str>,
    ) -> Option<Value> {
        let mut body = json!({
            "verb": WIRE["report"]["verb"],
            "operation": allow["operation"],
            "outcome": outcome,
        });
        if let Some(result) = result {
            body["result"] = result.into();
        }
        self.send(body).await
    }

    /// List the browser's pages under the call id `call_id`, as a runtime does, so EVY knows the
    /// open pages' addresses.
    async fn list_pages(&self, call_id: &str) {
        let reply = self.check(call_id, call("list_pages")).await;
        assert!(allowed(&reply), "{reply}");
        assert_eq!(reply["result"], wanted_result(), "{reply}");
        let listed = self
            .report_with(
                &reply,
                &WIRE["report"]["outcome"],
                Some(&FX.approvals.open_pages.to_string()),
            )
            .await;
        assert!(listed.is_some());
    }

    async fn run(&self, call_id: &str, call: &Value) -> Value {
        let reply = self.check(call_id, call).await;
        assert!(allowed(&reply), "{call_id}: {reply}");
        assert!(self.report(&reply).await.is_some());
        reply
    }
}

impl Host {
    fn hook(&self, session: String) -> Hook {
        Hook {
            endpoint: (self.observed.hook.current()).expect("a launch holds a token"),
            session,
        }
    }

    async fn hook_for(&mut self, chat: &str) -> Hook {
        self.wait_event(
            |e| matches!(e, Event::Chunk { conversation_id, .. } if conversation_id == chat),
        )
        .await;
        let session = self.snap().runtime.session_id.expect("a native session");
        self.hook(session)
    }

    async fn streaming(&mut self, text: &str) -> (String, Hook) {
        let chat = self.begin(None, text).await;
        let hook = self.hook_for(&chat).await;
        (chat, hook)
    }

    async fn streaming_request(&mut self, case: &IntentCase) -> (String, Hook) {
        self.send(Command::SendPrompt {
            conversation_id: None,
            text: case.text.clone(),
        });
        let (chat, _) = self.wait_started().await;
        let hook = self.hook_for(&chat).await;
        (chat, hook)
    }

    async fn questions(&mut self, count: usize) -> ApprovalView {
        let snap = self
            .wait_snap(&format!("{count} pending questions"), |s| {
                s.pending_approvals.len() == count
            })
            .await;
        snap.pending_approvals.last().cloned().expect("a question")
    }

    async fn next_question(&mut self, answered: &ApprovalView) -> ApprovalView {
        let key = answered.request.clone();
        let snap = self
            .wait_snap("the next question", |s| {
                s.pending_approvals.len() == 1 && s.pending_approvals[0].request != key
            })
            .await;
        snap.pending_approvals[0].clone()
    }

    fn answer(&self, view: &ApprovalView, decision: OwnerDecision) {
        self.send(Command::ResolvePermission {
            request: view.request.clone(),
            decision,
        });
    }

    /// Checks a call that asks the owner once, approves it and returns the hook's answer.
    async fn approve(&mut self, hook: &Hook, call_id: &str, call: &Value) -> Value {
        let waiting = hook.ask(call_id, call);
        let question = self.questions(1).await;
        self.answer(&question, OwnerDecision::Approve);
        waiting.await.unwrap().expect("an answer")
    }

    async fn stop(&mut self, chat: &str) -> TurnReply {
        self.send(Command::CancelTurn);
        self.finish(chat).await
    }

    async fn revoke(&mut self, id: &str) -> RevokeOutcome {
        self.send(Command::RevokeGrant {
            grant: id.to_owned(),
        });
        let Event::GrantRevoked { grant, outcome } = self
            .wait_event(|e| matches!(e, Event::GrantRevoked { .. }))
            .await
        else {
            unreachable!()
        };
        assert_eq!(grant, id);
        outcome
    }
}

fn decisions(view: &ApprovalView) -> Vec<OwnerDecision> {
    view.choices.iter().map(|c| c.decision).collect()
}

/// A host whose fake Pi keeps each turn open until the test stops or releases it, so questions
/// are answered mid-turn.
async fn approval_host(opts: Opts) -> (HostFixture, Host) {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    (fixture, host)
}

fn short_approvals() -> Opts {
    let short = &FX.approvals.short;
    Opts::tuned(|o| {
        o.timing.approvals.timeout = short.approval_timeout_ms;
        o.timing.intent.timeout = short.intent_timeout_ms;
        o.timing.page_subject.timeout = short.page_subject_timeout_ms;
    })
}

/// The scripted page namer: each fixture site's subject, by the address's site; the slow site
/// never answers. Counts the sites it was asked about.
fn scripted_pages() -> (PageScript, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let script: PageScript = Arc::new(move |address: &str, _title: Option<&str>| {
        let url = url::Url::parse(address).expect("an address");
        let host = url.host_str().unwrap_or_default();
        let site = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        seen.lock().unwrap().push(site.clone());
        if site == FX.approvals.slow_site {
            return Box::pin(std::future::pending());
        }
        let answer = FX.approvals.page_subjects.get(&site).cloned().flatten();
        Box::pin(std::future::ready(answer))
    });
    (script, asked)
}

fn scripted_intent() -> IntentScript {
    Arc::new(|text: &str| {
        let answer = FX
            .approvals
            .intents
            .values()
            .find(|case| case.text == text)
            .map(|case| case.candidates.to_string());
        Box::pin(std::future::ready(answer))
    })
}

/// What the permission database of the host in `dir` recorded.
fn permission_records(dir: &Path) -> PermissionRecords {
    PermissionRecords::open(&DataLayout::new(dir).permissions_db()).unwrap()
}

fn counted_intent(
    answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (IntentScript, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let script: IntentScript = Arc::new(move |text| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(answer(text)))
    });
    (script, calls)
}
