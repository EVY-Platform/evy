//! Offscreen PNGs (`harness = false`): renders the real views with `HeadlessAppContext` +
//! `capture_screenshot` (GPUI's offscreen renderer; no window server capture, so no Screen
//! Recording permission) from fixture state, and writes
//! PNGs in `target/screenshots/`, including the scheduling scene. The permission scenes (a
//! Pi overwrite question, a long Hermes diff, several
//! choices, a narrow window, a question from a background schedule and the permissions panel) go
//! to the fixture's approvals directory under the
//! repository root (`training/permissions/artifacts/approvals/screenshots/`, git-ignored).
//!
//! Run: `cargo test -p evy-desktop --test screenshots`. Exits non-zero if any capture fails.
//!
//! With `EVY_LIVE=1` it also renders a live scene set from two **real** engines (real Pi and
//! Hermes on this machine, the shared Ollama, real sync on loopback) into `target/screenshots/live/`;
//! see the `live` module.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result, anyhow};
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::Row;
use evy_host::acp::AgentInfo;
use evy_host::api::{
    ActiveTurn, ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk,
    ApprovalView, AuditOutcome, AuditView, ChunkKind, Command, Event, GrantView, HostSnapshot,
    LogLevel, LogLine, MissedSchedule, ModelState, OwnerDecision, PeerPath, PeerPathKind,
    PeerState, PeerStatus, RuntimeState, ScheduleRank, SwitchStatus, SwitchStep, ToolActivity,
};
use evy_host::engine::EngineHandle;
use evy_host::host_rank::HostRankSample;
use evy_host::record::{ConversationBody, RecordBody, RecordKind, TurnBody, now_ms};
use evy_host::runtime::{RuntimeDescription, RuntimeKind};
use evy_host::schedule::Occurrence;
use evy_host::store::Store;
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, HeadlessAppContext, Pixels, WindowBounds,
    WindowOptions, px, size,
};
use gpui_kit::test::TestWindowExt as _;
use tokio::sync::{mpsc, oneshot, watch};

#[path = "support/history.rs"]
mod history_support;
use history_support::FakeHistory;

#[path = "../../test-support/timing.rs"]
mod timing;
use timing::{Exceptions, TIMING, Timing};

/// Scenario data and the live run's exceptions to the shared test waits
/// (`config/fixtures/desktop/screenshots.json`).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    ids: Ids,
    windows: Windows,
    /// Where the permission scenes go, relative to the repository root.
    approvals_dir: PathBuf,
    host_rank: HostRankSample,
    debug_scroll_to_end: f32,
    peer_direct_addr: String,
    log_lines: LogLines,
    live: LiveFixture,
    /// The model tag recorded on seeded turns.
    model: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Ids {
    me: String,
    peer: String,
    ferry_conversation: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowSize {
    width: f32,
    height: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Windows {
    default: WindowSize,
    fullscreen: WindowSize,
    /// The narrowest window EVY opens at.
    narrow: WindowSize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LogLines {
    endpoint_bound: String,
    model_running: String,
    model_present: String,
    peer_connected: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveFixture {
    loopback: std::net::IpAddr,
    /// Below `target/tmp`: the runtime installs the live tests share, so a run downloads and
    /// builds each runtime once.
    installs_dir: String,
    /// `poll_ms`: the UI is pumped faster than the shared poll so the capture catches the
    /// switch mid-way, a step the shared interval can miss.
    timing: Exceptions,
}

/// `config/fixtures/host/recall.json`: the code planted on Pi and recalled on Hermes.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    code: String,
    plant: String,
    ask: String,
}

static RECALL: LazyLock<Recall> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/host/recall.json")).unwrap()
});

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../config/fixtures/desktop/screenshots.json"
    ))
    .unwrap()
});

fn me() -> &'static str {
    &FX.ids.me
}

fn peer() -> &'static str {
    &FX.ids.peer
}

fn ferry() -> &'static str {
    &FX.ids.ferry_conversation
}

/// `EVY_LIVE`, resolved through the host settings like every other switch.
fn live_scenes_enabled() -> bool {
    evy_host::config::Settings::resolve(&evy_host::config::Environment::from_process())
        .is_ok_and(|settings| settings.live_scenes())
}

fn main() {
    let out_dir = screenshots_dir();
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("screenshots: cannot create {}: {e}", out_dir.display());
        std::process::exit(1);
    }
    let scenes: [(&str, SceneFn, (f32, f32)); 7] = [
        (
            "empty",
            scene_empty,
            (FX.windows.default.width, FX.windows.default.height),
        ),
        (
            "streaming",
            scene_streaming,
            (FX.windows.default.width, FX.windows.default.height),
        ),
        (
            "reply-elsewhere",
            scene_reply_elsewhere,
            (FX.windows.default.width, FX.windows.default.height),
        ),
        (
            "debug-open",
            scene_debug_open,
            (FX.windows.default.width, FX.windows.default.height),
        ),
        (
            "switching",
            scene_switching,
            (FX.windows.default.width, FX.windows.default.height),
        ),
        (
            "fullscreen-debug",
            scene_fullscreen_debug,
            (FX.windows.fullscreen.width, FX.windows.fullscreen.height),
        ),
        (
            "scheduling",
            scene_scheduling,
            (FX.windows.default.width, FX.windows.default.height),
        ),
    ];
    let approvals_dir = approvals_dir();
    if let Err(e) = std::fs::create_dir_all(&approvals_dir) {
        eprintln!(
            "screenshots: cannot create {}: {e}",
            approvals_dir.display()
        );
        std::process::exit(1);
    }
    let default = (FX.windows.default.width, FX.windows.default.height);
    let approval_scenes: [(&str, SceneFn, (f32, f32)); 7] = [
        // Synthetic: an ordinary workspace write does not ask.
        ("pi-write", scene_approval_pi_write, default),
        ("hermes-long-diff", scene_approval_hermes_diff, default),
        ("multiple-options", scene_approval_options, default),
        (
            "narrow-window",
            scene_approval_options,
            (FX.windows.narrow.width, FX.windows.narrow.height),
        ),
        ("background-schedule", scene_approval_background, default),
        (
            "background-schedule-opened",
            scene_approval_background_opened,
            default,
        ),
        ("permissions-panel", scene_permissions_panel, default),
    ];
    let scenes =
        scenes
            .into_iter()
            .map(|(name, build, size)| (out_dir.join(format!("{name}.png")), build, size))
            .chain(approval_scenes.into_iter().map(|(name, build, size)| {
                (approvals_dir.join(format!("{name}.png")), build, size)
            }));
    let mut failed = 0;
    for (path, build, (w, h)) in scenes {
        let name = path.display().to_string();
        match capture(build, w, h, &path) {
            Ok((pw, ph)) => println!("screenshots: wrote {} ({pw}x{ph})", path.display()),
            Err(e) => {
                failed += 1;
                eprintln!("screenshots: {name} failed: {e:#}");
            }
        }
    }
    if live_scenes_enabled() {
        if let Err(e) = live::run(&out_dir.join("live")) {
            failed += 1;
            eprintln!("screenshots: live scenes failed: {e:#}");
        }
    } else {
        println!("screenshots: live scenes skipped (set EVY_LIVE=1)");
    }
    if failed > 0 {
        eprintln!("screenshots: {failed} scene(s) failed");
        std::process::exit(1);
    }
}

/// `target/screenshots`, wherever the target dir is (`CARGO_TARGET_TMPDIR` is `<target>/tmp`).
fn screenshots_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("CARGO_TARGET_TMPDIR has a parent")
        .join("screenshots")
}

/// The approvals directory under the repository root.
fn approvals_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .join(&FX.approvals_dir)
}

/// Builds a scene's fixture state on top of the open window.
type SceneFn = fn(&mut Scene) -> Result<()>;

/// Everything a scene can poke: the open window, the root view, and the fabricated engine ends.
struct Scene {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    app: Entity<AppView>,
    events: mpsc::UnboundedSender<Event>,
    snapshot: watch::Sender<HostSnapshot>,
    /// Seeds the fake history responder (only test support reads it).
    store: Arc<Store>,
    history: FakeHistory,
    _commands: mpsc::UnboundedReceiver<Command>,
    _done: oneshot::Sender<()>,
    _dir: tempfile::TempDir,
}

impl Scene {
    fn send(&self, event: Event) {
        self.events.send(event).expect("view alive");
    }

    fn set_snapshot(&self, f: impl FnOnce(&mut HostSnapshot)) {
        self.snapshot.send_modify(f);
    }

    fn open_conversation(&mut self, id: &str) -> Result<()> {
        let app = self.app.clone();
        let id = id.to_string();
        self.cx.update_window(self.window, |_, window, cx| {
            app.update(cx, |a, cx| {
                a.chat()
                    .clone()
                    .update(cx, |chat, cx| chat.open(Some(id), window, cx))
            })
        })?;
        self.cx.run_until_parked();
        Ok(())
    }

    fn open_debug(&mut self) {
        let app = self.app.clone();
        self.cx
            .update(|cx| app.update(cx, |a, cx| a.set_debug_open(true, cx)));
        self.cx.run_until_parked();
    }

    /// Click an element of the window, as I would.
    fn click(&mut self, id: &str) -> Result<()> {
        let id = gpui::SharedString::from(id.to_string());
        self.cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })?;
        self.cx.run_until_parked();
        Ok(())
    }

    fn stream(&self, conversation: &str, user: &str, runtime: RuntimeKind, chunks: &[&str]) {
        self.send(Event::TurnStarted {
            conversation_id: conversation.into(),
            turn_id: format!("{conversation}-streaming"),
            user_text: user.into(),
            runtime,
            scheduled: false,
            title: evy_host::record::title_from_prompt(
                user,
                evy_host::config::Settings::defaults()
                    .engine()
                    .limits
                    .title_chars,
            ),
        });
        for chunk in chunks {
            self.send(Event::Chunk {
                conversation_id: conversation.into(),
                kind: ChunkKind::Message,
                text: (*chunk).into(),
            });
        }
    }
}

fn capture(build: SceneFn, w: f32, h: f32, path: &Path) -> Result<(u32, u32)> {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(gpui_kit::assets::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(evy_desktop::init);

    let dir = tempfile::tempdir()?;
    let store = Arc::new(Store::open(
        &dir.path().join("evy.db"),
        &evy_host::config::Settings::defaults().engine().store,
    )?);
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (snapshot_tx, snapshot_rx) = watch::channel(base_snapshot(&store));
    let (done_tx, done_rx) = oneshot::channel();
    let (history_tx, history) = FakeHistory::start(store.clone(), cx.foreground_executor());
    let handle = EngineHandle {
        commands: commands_tx,
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };

    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(w), px(h)),
                })),
                focus: false,
                show: false,
                ..Default::default()
            },
            cx,
            move |window, cx| cx.new(|cx| AppView::new(handle, window, cx)),
        )
    });
    cx.run_until_parked();
    let (window, app) = ready(opening).context("opening the window")??;

    let mut scene = Scene {
        cx,
        window,
        app,
        events: events_tx,
        snapshot: snapshot_tx,
        store,
        history,
        _commands: commands_rx,
        _done: done_tx,
        _dir: dir,
    };
    build(&mut scene)?;
    save_png(&mut scene.cx, scene.window, path)
}

/// Settle the window, render it offscreen and write the PNG.
fn save_png(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    path: &Path,
) -> Result<(u32, u32)> {
    cx.run_until_parked();
    // Two frames: the message list measures rows on the first and settles at the tail on the next.
    for _ in 0..2 {
        cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
        cx.run_until_parked();
    }
    let image = cx
        .capture_screenshot(window)
        .context("offscreen renderer")?;
    image
        .save(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok((image.width(), image.height()))
}

fn ready<T: 'static>(task: gpui::Task<T>) -> Result<T> {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(v) => Ok(v),
        std::task::Poll::Pending => Err(anyhow!("task not finished; run the executor first")),
    }
}

// ---- fixture data -------------------------------------------------------------------------------

fn base_snapshot(store: &Store) -> HostSnapshot {
    let mut s = HostSnapshot::new(
        me(),
        "A",
        "/Users/me/Library/Application Support/EVY/a",
        RuntimeKind::Pi,
    );
    s.runtime.state = RuntimeState::Ready;
    s.model.state = ModelState::Ready;
    s.counts = store.counts().unwrap_or_default();
    s
}

/// A fully populated snapshot, as a host that has been up for a while would publish.
fn rich_snapshot(store: &Store) -> HostSnapshot {
    let now = now_ms();
    let mut s = base_snapshot(store);
    s.host_rank = Some(HostRankSample {
        measured_at_ms: now - 2_000,
        ..FX.host_rank
    });
    s.schedule_rank = ScheduleRank::Ranked {
        position: 1,
        eligible: 2,
        legacy: false,
    };
    s.runtime.description = Some(RuntimeDescription {
        kind: RuntimeKind::Pi,
        install: "~/Library/Application Support/EVY/a/runtimes/installs/pi-4c1e9a7d20b35f68".into(),
        command: "…/pi-4c1e9a7d20b35f68/node/bin/node …/pi-4c1e9a7d20b35f68/pi-acp/dist/index.js"
            .into(),
        session_cwd: "~/Library/Application Support/EVY/a/runtimes/pi/workspace".into(),
        versions: [("pi", "1.8.0"), ("pi-acp", "69377cb5")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    });
    s.runtime.agent = Some(AgentInfo {
        name: "pi-acp".into(),
        version: "0.4.2".into(),
        protocol_version: 1,
        // `serde_json::Value: FromStr`; inferred, so this test needs no serde_json dependency.
        capabilities:
            r#"{"loadSession":true,"sessionCapabilities":{"close":{},"delete":{},"list":{}}}"#
                .parse()
                .expect("valid JSON"),
    });
    s.runtime.session_id = Some("evy-0193b6f1-02aa-7c3d-8e4f-a1b2c3d4e5f6".into());
    s.runtime.context_used = Some(3_412);
    s.runtime.context_size = Some(65_536);
    s.runtime.last_turn_ms = Some(2_380);
    s.runtime.restart_count = 0;
    s.runtime.started_at_ms = Some(now - 14 * 60_000);
    s.model.managed = true;
    s.model.version = Some("0.40.21".into());
    s.model.loaded = true;
    s.model.runner = Some("mlx".into());
    s.model.context_length = Some(65_536);
    let mut peer = PeerStatus::new(peer());
    peer.name = Some("B".into());
    peer.state = PeerState::Connected;
    peer.path = Some(PeerPath {
        kind: PeerPathKind::Direct,
        addr: FX.peer_direct_addr.clone(),
    });
    peer.last_sync_ms = Some(now - 4_000);
    peer.records_sent = 9;
    peer.records_received = 3;
    s.peers = vec![peer];
    s.cursors = store.cursors().unwrap_or_default();
    s.counts = store.counts().unwrap_or_default();
    s.counts.runtime_sessions = 2;
    s
}

fn add_conversation(store: &Store, origin: &str, id: &str, title: &str, at: i64) {
    let body = RecordBody::Conversation(ConversationBody {
        id: id.into(),
        title: title.into(),
        created_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Conversation, id, body.to_value())
        .expect("append conversation");
}

#[allow(clippy::too_many_arguments)]
fn add_turn(
    store: &Store,
    origin: &str,
    conversation: &str,
    n: u32,
    user: &str,
    reply: &str,
    runtime: RuntimeKind,
    at: i64,
) {
    let id = format!("{conversation}-t{n}");
    let body = RecordBody::Turn(TurnBody {
        id: id.clone(),
        conversation_id: conversation.into(),
        parent_turn_id: None,
        runtime,
        model: FX.model.clone(),
        user_text: user.into(),
        assistant_text: reply.into(),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: at - 2_000,
        completed_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Turn, &id, body.to_value())
        .expect("append turn");
}

/// A sidebar's worth of chats, plus the ferry conversation with turns from both hosts.
fn seed(store: &Store, ferry_turns: usize) {
    let now = now_ms();
    let min = 60_000;
    let others = [
        ("Weekly groceries", 3 * 60 * min),
        ("Reply to the landlord about the boiler", 26 * 60 * min),
        ("Rust lifetimes question", 2 * 24 * 60 * min),
        ("Birthday ideas for Maya", 4 * 24 * 60 * min),
        ("Translate the museum opening hours", 9 * 24 * 60 * min),
    ];
    for (i, (title, ago)) in others.iter().enumerate() {
        let id = format!("other-{i}");
        add_conversation(store, me(), &id, title, now - ago);
    }
    add_conversation(
        store,
        me(),
        ferry(),
        "Ferry to Naxos on Friday",
        now - 40 * min,
    );
    let turns: [(&str, &str, &str, RuntimeKind, &str); 4] = [
        (
            me(),
            "My ferry booking code is ZX-4471. Can you keep it for Friday?",
            "Got it. Your ferry booking code is **ZX-4471**. I'll have it ready on Friday.",
            RuntimeKind::Pi,
            "",
        ),
        (
            peer(),
            "What time should I leave for the port?",
            "The 07:30 ferry starts boarding about 30 minutes before departure. Leaving home by \
             **06:40** leaves time for:\n\n- the 20-minute drive to Piraeus\n- parking and a coffee\n\
             - boarding by 07:00",
            RuntimeKind::Hermes,
            "",
        ),
        (
            me(),
            "Can you write a short packing list?",
            "Here is a light list for a day trip:\n\n1. Passport or ID and the booking code `ZX-4471`\n\
             2. Sunscreen, hat and sunglasses\n3. A refillable water bottle\n4. Swimsuit and a \
             small towel\n5. Phone charger",
            RuntimeKind::Pi,
            "",
        ),
        (
            me(),
            "Is it worth booking a car on the island?",
            "For one day, probably not. The bus from the port reaches **Chora** and the main \
             beaches every 30 minutes, and most of the old town is walkable. A car helps only if \
             you want the mountain villages like *Halki* or *Apiranthos*.",
            RuntimeKind::Hermes,
            "",
        ),
    ];
    for (n, (origin, user, reply, runtime, _)) in turns.iter().take(ferry_turns).enumerate() {
        let at = now - (35 - 8 * n as i64) * min;
        add_turn(
            store,
            origin,
            ferry(),
            n as u32 + 1,
            user,
            reply,
            *runtime,
            at,
        );
    }
}

fn log_lines(scene: &Scene) {
    let lines: &[(LogLevel, &str, &str)] = &[
        (
            LogLevel::Info,
            "engine",
            "host A starting (data dir ~/Library/Application Support/EVY/a)",
        ),
        (LogLevel::Info, "sync", &FX.log_lines.endpoint_bound),
        (LogLevel::Info, "model", &FX.log_lines.model_running),
        (LogLevel::Info, "model", &FX.log_lines.model_present),
        (
            LogLevel::Info,
            "pi",
            "Pi install pi-4c1e9a7d20b35f68 checked",
        ),
        (
            LogLevel::Info,
            "pi",
            "starting …/pi-4c1e9a7d20b35f68/node/bin/node …/pi-acp/dist/index.js",
        ),
        (
            LogLevel::Info,
            "acp",
            "initialize: pi-acp 0.4.2, protocol 1 (312 ms)",
        ),
        (LogLevel::Info, "engine", "runtime pi ready"),
        (LogLevel::Info, "sync", &FX.log_lines.peer_connected),
        (LogLevel::Info, "sync", "received 3 records from c41d0e9b"),
        (
            LogLevel::Debug,
            "acp",
            "session/load evy-0193b6f1: dropped 6 replay updates",
        ),
        (
            LogLevel::Info,
            "engine",
            "turn 0193b6f2 committed in 2380 ms",
        ),
        (
            LogLevel::Warn,
            "model",
            "served context 32768 is below 65536 while Hermes is selected",
        ),
        (LogLevel::Info, "sync", "sent 2 records to c41d0e9b"),
        (
            LogLevel::Error,
            "acp",
            "unknown sessionUpdate variant \"plan_v2\" (logged and skipped)",
        ),
        (
            LogLevel::Info,
            "engine",
            "turn 0193b6f3 committed in 1904 ms",
        ),
    ];
    for (level, source, message) in lines {
        scene.send(Event::Log(LogLine::new(*level, *source, *message)));
    }
}

// ---- scenes -------------------------------------------------------------------------------------

/// First launch: no chats, runtime ready, the empty state.
fn scene_empty(_scene: &mut Scene) -> Result<()> {
    Ok(())
}

fn scene_scheduling(scene: &mut Scene) -> Result<()> {
    let prompt = "Ask me a geography quiz question".to_string();
    let conversation = "quiz-chat";
    let now = now_ms();
    scene.store.append_local(
        me(),
        RecordKind::Conversation,
        conversation,
        RecordBody::Conversation(ConversationBody {
            id: conversation.into(),
            title: "Geography quiz".into(),
            created_at_ms: now - 7 * 24 * 60 * 60 * 1000,
        })
        .to_value(),
    )?;
    scene.set_snapshot(|snapshot| {
        snapshot.missed_schedules = vec![MissedSchedule {
            conversation_id: conversation.into(),
            prompt: prompt.clone(),
            version: "one".into(),
            // Three missed weeks: one question, answered with one catch-up run.
            occurrences: (1..=3)
                .rev()
                .map(|weeks| {
                    Occurrence::due("geography-quiz", now - weeks * 7 * 24 * 60 * 60 * 1000)
                })
                .collect(),
            capped: false,
        }];
        snapshot.runtime.state = RuntimeState::Busy;
        snapshot.active_turn = Some(ActiveTurn {
            conversation_id: conversation.into(),
            runtime: RuntimeKind::Pi,
            user_text: prompt.clone(),
            started_at_ms: now,
            cancelling: false,
            scheduled: true,
        });
    });
    scene.send(Event::StoreChanged);
    scene.open_conversation(conversation)?;
    scene.send(Event::TurnStarted {
        conversation_id: conversation.into(),
        turn_id: format!("{conversation}-scheduled"),
        title: evy_host::record::title_from_prompt(
            &prompt,
            evy_host::config::Settings::defaults()
                .engine()
                .limits
                .title_chars,
        ),
        user_text: prompt,
        runtime: RuntimeKind::Pi,
        scheduled: true,
    });
    scene.send(Event::ToolActivity {
        conversation_id: conversation.into(),
        activity: ToolActivity {
            id: "call-one".into(),
            title: Some("Read current time".into()),
            status: Some("completed".into()),
            input: None,
            output: None,
        },
    });
    scene.send(Event::Chunk {
        conversation_id: conversation.into(),
        kind: ChunkKind::Message,
        text: "Which country has the longest coastline?".into(),
    });
    Ok(())
}

/// A reply streaming below stored turns (one of them synced from host B, answered by Hermes).
fn scene_streaming(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: ferry().into(),
            runtime: RuntimeKind::Pi,
            user_text: "And what was my booking code again?".into(),
            started_at_ms: now_ms() - 1_200,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.stream(
        ferry(),
        "And what was my booking code again?",
        RuntimeKind::Pi,
        &[
            "Your booking code is ",
            "**ZX-4471**. Show it at the ",
            "gate together with",
        ],
    );
    Ok(())
}

/// The first reply of a new chat streams while I read another chat: that chat is not stored yet,
/// so the composer offers "Show reply" (the way back to it and its Stop button).
fn scene_reply_elsewhere(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    let new_chat = "0193b6f4-1d2e-7f30-8a4b-5c6d7e8f9a0b";
    let prompt = "Suggest three day trips from Athens";
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: new_chat.into(),
            runtime: RuntimeKind::Pi,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 2_400,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.stream(
        new_chat,
        prompt,
        RuntimeKind::Pi,
        &["1. **Cape Sounion**: the temple of Poseidon at sunset"],
    );
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    Ok(())
}

/// Debug panel open next to a finished conversation.
fn scene_debug_open(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 3);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| *s = snapshot);
    scene.send(Event::StoreChanged);
    log_lines(scene);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.open_debug();
    Ok(())
}

/// Hot-swap in progress: Pi → Hermes, Hermes starting, sending paused with a reason.
fn scene_switching(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = RuntimeKind::Pi;
        s.runtime = evy_host::api::RuntimeStatus::new(RuntimeKind::Hermes);
        s.runtime.state = RuntimeState::Starting;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Start,
            started_at_ms: now_ms() - 3_000,
            error: None,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    // A draft typed while waiting stays in the composer.
    let app = scene.app.clone();
    scene.cx.update_window(scene.window, |_, window, cx| {
        let composer = app.read(cx).chat().read(cx).composer().clone();
        composer.update(cx, |state, cx| {
            state.set_value("Remind me of the code on Friday morning", window, cx)
        });
    })?;
    Ok(())
}

/// Native full screen on a 16" MacBook Pro (1728×1117) with the debug panel open.
fn scene_fullscreen_debug(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 4);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| *s = snapshot);
    scene.send(Event::StoreChanged);
    log_lines(scene);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.open_debug();
    // The log is the panel's last section: show the end of the scroll.
    scene.cx.update_window(scene.window, |_, window, cx| {
        window.render_frame(cx);
        let to_end =
            gpui::ScrollDelta::Pixels(gpui::point(Pixels::ZERO, px(FX.debug_scroll_to_end)));
        window.scroll("debug-sections", to_end, cx);
    })?;
    Ok(())
}

// ---- permission scenes --------------------------------------------------------------------------

/// What a scene's question says and offers.
struct Ask<'a> {
    request: &'a str,
    conversation: &'a str,
    runtime: RuntimeKind,
    scheduled: bool,
    kind: ApprovalKind,
    risk: ApprovalRisk,
    category: &'a str,
    remembers: Option<&'a str>,
    question: &'a str,
    explanation: &'a str,
    effect: &'a [(&'a str, &'a str)],
    details: String,
    choices: &'a [(OwnerDecision, &'a str)],
    /// Seconds left to answer.
    secs_left: i64,
}

impl Ask<'_> {
    fn view(&self) -> ApprovalView {
        ApprovalView {
            request: ApprovalKey(self.request.into()),
            conversation_id: self.conversation.into(),
            runtime: self.runtime,
            scheduled: self.scheduled,
            kind: self.kind,
            risk: self.risk,
            category: self.category.into(),
            remembers: self.remembers.map(str::to_string),
            question: self.question.into(),
            explanation: self.explanation.into(),
            effect: self
                .effect
                .iter()
                .map(|(label, value)| ApprovalFact {
                    label: (*label).into(),
                    value: (*value).into(),
                })
                .collect(),
            details: self.details.clone(),
            details_clipped: false,
            choices: self
                .choices
                .iter()
                .map(|(decision, label)| ApprovalChoice {
                    decision: *decision,
                    label: (*label).into(),
                })
                .collect(),
            expires_at_ms: now_ms() + self.secs_left * 1_000,
        }
    }
}

/// The ferry chat open with EVY replying to `prompt` in it, and `questions` pending.
fn asking_in_ferry(
    scene: &mut Scene,
    prompt: &str,
    runtime: RuntimeKind,
    reply: &[&str],
    questions: Vec<ApprovalView>,
) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = runtime;
        s.runtime.kind = runtime;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: ferry().into(),
            runtime,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 3_000,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.stream(ferry(), prompt, runtime, reply);
    scene.cx.run_until_parked();
    scene.set_snapshot(move |s| s.pending_approvals = questions);
    scene.cx.run_until_parked();
    Ok(())
}

/// Pi asks before replacing an existing workspace file. This scene shows its details.
fn scene_approval_pi_write(scene: &mut Scene) -> Result<()> {
    let details = [
        "Pi · write",
        "path: /workspace/trip-notes/packing-list.md",
        "+ # Packing list for Naxos",
        "+ - Passport or ID and the booking code ZX-4471",
        "+ - Sunscreen, hat and sunglasses",
        "+ - A refillable water bottle",
        "+ - Swimsuit and a small towel",
        "+ - Phone charger",
    ]
    .join("\n");
    let ask = Ask {
        request: "pi-write",
        conversation: ferry(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: "file",
        remembers: Some("changes to files in trip-notes"),
        question: "Can EVY create packing-list.md in my trip notes?",
        explanation: "It will hold the packing list I asked for. Nothing else in the folder changes.",
        effect: &[
            ("File", "trip-notes/packing-list.md"),
            ("Change", "New file, 7 lines"),
        ],
        details,
        choices: &[
            (OwnerDecision::Approve, "Create file"),
            (OwnerDecision::Remember, "Create and allow file changes"),
            (OwnerDecision::Decline, "Don't create"),
        ],
        secs_left: 105,
    };
    asking_in_ferry(
        scene,
        "Save that packing list in my trip notes",
        RuntimeKind::Pi,
        &["I'll save it as a new note."],
        vec![ask.view()],
    )?;
    scene.click("approval-details-toggle")
}

/// Hermes asks to apply a long, high-risk diff: the details scroll, the buttons stay put.
fn scene_approval_hermes_diff(scene: &mut Scene) -> Result<()> {
    let mut lines = vec![
        "Hermes · patch".to_string(),
        "--- a/trip-planner/booking.py".to_string(),
        "+++ b/trip-planner/booking.py".to_string(),
        "@@ -12,31 +12,48 @@ def book_ferry(route, date, passengers):".to_string(),
    ];
    for n in 0..48 {
        lines.push(format!(
            "+    fare_{n} = quote(route, date, passengers, seat_class=\"economy\", retries={n})"
        ));
        if n % 3 == 0 {
            lines.push(format!("-    fare_{n} = quote(route, date)"));
        }
    }
    let ask = Ask {
        request: "hermes-diff",
        conversation: ferry(),
        runtime: RuntimeKind::Hermes,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::High,
        category: "code",
        remembers: None,
        question: "Can EVY change booking.py in my trip planner?",
        explanation: "It rewrites how fares are fetched. This change runs my code the next time you book.",
        effect: &[
            ("File", "trip-planner/booking.py"),
            ("Change", "48 lines added, 16 removed"),
        ],
        details: lines.join("\n"),
        choices: &[
            (OwnerDecision::Approve, "Apply change"),
            (OwnerDecision::Decline, "Don't change"),
        ],
        secs_left: 72,
    };
    asking_in_ferry(
        scene,
        "Make the ferry booking script retry when a fare lookup fails",
        RuntimeKind::Hermes,
        &["I've prepared the change to `booking.py`."],
        vec![ask.view()],
    )?;
    scene.click("approval-details-toggle")
}

/// An email send with approve, remember and decline, and two more questions waiting.
fn scene_approval_options(scene: &mut Scene) -> Result<()> {
    let send = Ask {
        request: "send-email",
        conversation: ferry(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: "email",
        remembers: Some("email actions for alice@example.com"),
        question: "Send this email to Alice Chen at alice@example.com?",
        explanation: "I asked for a draft, so sending is a separate step.",
        effect: &[
            ("To", "Alice Chen <alice@example.com>"),
            ("Subject", "Naxos on Friday"),
            (
                "Message",
                "The 6 pm flight works for me. Shall we go together? I'll bring the ferry \
                 booking code ZX-4471.",
            ),
            ("Attachment", "packing-list.md"),
        ],
        details: "Pi · send_email\nto: alice@example.com\nattachments: 1".into(),
        choices: &[
            (OwnerDecision::Approve, "Send"),
            (OwnerDecision::Remember, "Send and allow email actions"),
            (OwnerDecision::Decline, "Cancel"),
        ],
        secs_left: 118,
    };
    let balance = Ask {
        request: "read-balance",
        kind: ApprovalKind::Access,
        category: "bank balance",
        remembers: None,
        question: "Can EVY read the balance of my account ending in 4821?",
        details: "Pi · bank.read_balance\naccount: ending in 4821".into(),
        ..send
    };
    asking_in_ferry(
        scene,
        "Email Alice about the 6 pm flight and check I can afford the trip",
        RuntimeKind::Pi,
        &["Here's the draft. "],
        vec![send.view(), balance.view(), {
            let mut booking = balance.view();
            booking.request = ApprovalKey("book-table".into());
            booking
        }],
    )
}

/// A scheduled run asks in its own chat while I read the ferry chat.
fn background_schedule(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 3);
    let quiz = "weekly-plan";
    let prompt = "Every Monday at 8: plan my week from my calendar";
    let now = now_ms();
    add_conversation(
        &scene.store,
        me(),
        quiz,
        "Weekly plan",
        now - 3 * 24 * 60 * 60_000,
    );
    let snapshot = rich_snapshot(&scene.store);
    let ask = Ask {
        request: "calendar",
        conversation: quiz,
        runtime: RuntimeKind::Pi,
        scheduled: true,
        kind: ApprovalKind::Access,
        risk: ApprovalRisk::Low,
        category: "calendar",
        remembers: Some("reading the Work calendar"),
        question: "Can EVY read my Work calendar for next week?",
        explanation: "My Monday schedule plans the week from it. This only lets EVY read events.",
        effect: &[("Calendar", "Work"), ("Dates", "Dec 14 to Dec 20")],
        details: "Pi · calendar.list_events\ncalendar: work\nrange: 2026-12-14..2026-12-20".into(),
        choices: &[
            (OwnerDecision::Approve, "Allow this read"),
            (OwnerDecision::Remember, "Always allow reading Work"),
            (OwnerDecision::Decline, "Don't allow"),
        ],
        secs_left: 96,
    };
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: quiz.into(),
            runtime: RuntimeKind::Pi,
            user_text: prompt.into(),
            started_at_ms: now - 4_000,
            cancelling: false,
            scheduled: true,
        });
        s.pending_approvals = vec![ask.view()];
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.send(Event::TurnStarted {
        conversation_id: quiz.into(),
        turn_id: format!("{quiz}-scheduled"),
        user_text: prompt.into(),
        runtime: RuntimeKind::Pi,
        scheduled: true,
        title: "Weekly plan".into(),
    });
    scene.cx.run_until_parked();
    Ok(())
}

/// The background-chat link says EVY is asking.
fn scene_approval_background(scene: &mut Scene) -> Result<()> {
    background_schedule(scene)
}

/// After following the link: the question, marked as started by a schedule.
fn scene_approval_background_opened(scene: &mut Scene) -> Result<()> {
    background_schedule(scene)?;
    scene.click("show-reply")
}

/// The permissions panel: two remembered permissions and the recent history.
fn scene_permissions_panel(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 3);
    let snapshot = rich_snapshot(&scene.store);
    let now = now_ms();
    let day = 24 * 60 * 60_000;
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.grants = vec![
            GrantView {
                id: "g-mail".into(),
                kind: ApprovalKind::Action,
                category: "email".into(),
                account: Some("alice@example.com".into()),
                scope: None,
                granted_at_ms: now - 2 * day,
                expires_at_ms: now + 28 * day,
            },
            GrantView {
                id: "g-docs".into(),
                kind: ApprovalKind::Access,
                category: "documents".into(),
                account: None,
                scope: Some("Trip planning folder".into()),
                granted_at_ms: now - 9 * day,
                expires_at_ms: now + 21 * day,
            },
        ];
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.click("toggle-permissions")?;
    let history = [
        (
            5,
            AuditOutcome::Denied,
            "email",
            "I declined an email action.",
        ),
        (
            40,
            AuditOutcome::Completed,
            "payments",
            "EVY paid for one restaurant booking.",
        ),
        (
            90,
            AuditOutcome::Unknown,
            "email",
            "EVY isn't sure the email to Alice went out. It won't send it again by itself.",
        ),
        (
            200,
            AuditOutcome::Expired,
            "bank balance",
            "A question about my bank balance timed out.",
        ),
    ]
    .into_iter()
    .map(|(mins, outcome, category, summary)| AuditView {
        ts_ms: now - mins * 60_000,
        kind: Some(ApprovalKind::Action),
        category: category.into(),
        outcome,
        summary: summary.into(),
        added_by_evy: false,
    })
    .collect();
    scene.history.set_permissions(history);
    scene.click("show-history")?;
    Ok(())
}

// ---- live scenes (EVY_LIVE=1) -------------------------------------------------------------------

/// Two real engines started exactly as the app starts them (`Engine::start`: real Pi and Hermes
/// adapters, the shared Ollama, real sync bound to fixed loopback ports and given each
/// other's address), each rendered in its own offscreen window. Messages are typed into the real
/// composer and sent with Enter; the switch goes through `Command::SwitchRuntime` (clicking the
/// switcher is covered by the view tests).
///
/// Writes `target/screenshots/live/`: `01-pi-reply`, `02-switching`, `03-hermes-continues`,
/// `04-debug-panel` (+ `04b-debug-panel-scrolled`, `04c-debug-panel-bottom`), `05-host-a`,
/// `06-host-b`.
mod live {
    use std::net::{SocketAddr, UdpSocket};
    use std::time::{Duration, Instant};

    use anyhow::bail;
    use evy_desktop::app_view::ShutdownState;
    use evy_host::config::{DataLayout, HostConfig, host_id};
    use evy_host::engine::Engine;
    use gpui_kit::component::input::InputEvent;

    use super::*;

    /// The shared waits with the live run's exceptions.
    static T: LazyLock<Timing> = LazyLock::new(|| TIMING.except(&FX.live.timing));

    /// One host: its window and the engine ends the scenes need.
    struct Live {
        name: &'static str,
        window: AnyWindowHandle,
        app: Entity<AppView>,
        commands: mpsc::UnboundedSender<Command>,
        snapshot: watch::Receiver<HostSnapshot>,
    }

    /// A saved reply as the chat view renders it.
    struct Reply {
        text: String,
        runtime: RuntimeKind,
        from: Option<String>,
    }

    impl Live {
        fn snap(&self) -> HostSnapshot {
            self.snapshot.borrow().clone()
        }

        fn open_conversation(&self, cx: &mut HeadlessAppContext) -> Option<String> {
            let app = self.app.clone();
            cx.update(|cx| {
                app.read(cx)
                    .chat()
                    .read(cx)
                    .open_conversation()
                    .map(str::to_owned)
            })
        }

        /// Type `text` into the composer and press Enter.
        fn type_and_send(&self, cx: &mut HeadlessAppContext, text: &str) -> Result<()> {
            println!("screenshots: [{}] > {text}", self.name);
            let app = self.app.clone();
            let text = text.to_owned();
            cx.update_window(self.window, |_, window, cx| {
                let composer = app.read(cx).chat().read(cx).composer().clone();
                composer.update(cx, |state, cx| {
                    state.set_value(text, window, cx);
                    cx.emit(InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    });
                });
            })?;
            cx.run_until_parked();
            let app = self.app.clone();
            let left = cx.update(|cx| {
                app.read(cx)
                    .chat()
                    .read(cx)
                    .composer()
                    .read(cx)
                    .value()
                    .to_string()
            });
            if !left.is_empty() {
                bail!("[{}] the composer did not send {left:?}", self.name);
            }
            Ok(())
        }

        fn open(&self, cx: &mut HeadlessAppContext, conversation: &str) -> Result<()> {
            let app = self.app.clone();
            let id = conversation.to_owned();
            cx.update_window(self.window, |_, window, cx| {
                let chat = app.read(cx).chat().clone();
                chat.update(cx, |chat, cx| chat.open(Some(id), window, cx));
            })?;
            cx.run_until_parked();
            Ok(())
        }

        fn set_debug_open(&self, cx: &mut HeadlessAppContext, open: bool) {
            let app = self.app.clone();
            cx.update(|cx| app.update(cx, |a, cx| a.set_debug_open(open, cx)));
            cx.run_until_parked();
        }

        /// Idle, ready on `kind`, no switch.
        fn ready_on(&self, kind: RuntimeKind) -> bool {
            let s = self.snap();
            s.runtime.kind == kind
                && s.runtime.state == RuntimeState::Ready
                && s.switch.is_none()
                && s.active_turn.is_none()
        }

        /// The open chat's saved replies, once nothing streams or waits for a read (a row count
        /// alone could take a streaming or pending pair for a commit).
        fn replies(&self, cx: &mut HeadlessAppContext) -> Option<Vec<Reply>> {
            let app = self.app.clone();
            cx.update(|cx| {
                let chat = app.read(cx).chat().read(cx);
                if chat.is_replying() || chat.has_pending() {
                    return None;
                }
                Some(
                    chat.rows()
                        .iter()
                        .filter_map(|row| match row {
                            Row::Reply {
                                text,
                                runtime,
                                from,
                                ..
                            } => Some(Reply {
                                text: text.to_string(),
                                runtime: *runtime,
                                from: from.as_ref().map(|f| f.to_string()),
                            }),
                            _ => None,
                        })
                        .collect(),
                )
            })
        }

        fn saved_replies(&self, cx: &mut HeadlessAppContext) -> usize {
            self.replies(cx).map_or(0, |r| r.len())
        }

        /// The sidebar's turn count for `conversation`, once the list shows it.
        fn listed_turns(&self, cx: &mut HeadlessAppContext, conversation: &str) -> u64 {
            let app = self.app.clone();
            cx.update(|cx| {
                app.read(cx)
                    .sidebar()
                    .read(cx)
                    .conversations()
                    .iter()
                    .find(|c| c.id == conversation)
                    .map_or(0, |c| c.turn_count)
            })
        }

        /// Scroll the debug panel's sections down by `by` logical pixels (a real wheel event).
        fn scroll_debug_sections(&self, cx: &mut HeadlessAppContext, by: f32) -> Result<()> {
            cx.update_window(self.window, |_, window, cx| {
                window.scroll(
                    "debug-sections",
                    gpui::ScrollDelta::Pixels(gpui::point(Pixels::ZERO, px(-by))),
                    cx,
                )
            })?;
            cx.run_until_parked();
            Ok(())
        }

        fn connected(&self) -> bool {
            self.snap()
                .peers
                .iter()
                .any(|p| p.state == PeerState::Connected)
        }

        fn capture(&self, cx: &mut HeadlessAppContext, path: &Path) -> Result<()> {
            let (w, h) = save_png(cx, self.window, path)?;
            println!("screenshots: wrote {} ({w}x{h})", path.display());
            Ok(())
        }
    }

    /// Pump the UI until `done` holds (real time; the engines run on tokio threads).
    fn wait(
        cx: &mut HeadlessAppContext,
        what: &str,
        limit: Duration,
        mut done: impl FnMut(&mut HeadlessAppContext) -> bool,
    ) -> Result<Duration> {
        let started = Instant::now();
        loop {
            cx.run_until_parked();
            if done(cx) {
                cx.run_until_parked();
                println!("screenshots: {what} after {:?}", started.elapsed());
                return Ok(started.elapsed());
            }
            if started.elapsed() > limit {
                bail!("timed out after {limit:?} waiting for {what}");
            }
            std::thread::sleep(T.poll());
        }
    }

    /// Both hosts' runtime processes: every process working inside their data dirs (each
    /// runtime works in its workspace there). Ended on drop (also when a scene fails).
    struct Runtimes(Vec<PathBuf>);

    impl Runtimes {
        fn left(&self) -> Vec<(u32, String)> {
            use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
            let roots: Vec<PathBuf> = self
                .0
                .iter()
                .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
                .collect();
            let Ok(mut system) = System::new() else {
                return Vec::new();
            };
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .with_cwd(UpdateKind::Always)
                    .with_cmd(UpdateKind::Always),
            );
            system
                .processes()
                .iter()
                .filter_map(|(pid, process)| {
                    let cwd = process.cwd()?;
                    roots.iter().any(|root| cwd.starts_with(root)).then(|| {
                        let cmd: Vec<String> = process
                            .cmd()
                            .iter()
                            .map(|a| a.to_string_lossy().into_owned())
                            .collect();
                        (pid.as_u32(), cmd.join(" "))
                    })
                })
                .collect()
        }
    }

    impl Drop for Runtimes {
        fn drop(&mut self) {
            for (pid, _) in self.left() {
                let pid = pid as libc::pid_t;
                // SAFETY: plain signals to processes of this test's data dirs.
                unsafe {
                    let group = libc::getpgid(pid);
                    if group > 0 {
                        libc::kill(-group, libc::SIGKILL);
                    }
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            // The staged gates are sealed read-only: open them so the data dirs can be removed.
            use std::os::unix::fs::PermissionsExt;
            for dir in &self.0 {
                let policies = DataLayout::new(dir).policies_dir();
                for entry in std::fs::read_dir(policies).into_iter().flatten().flatten() {
                    let mode = evy_host::contracts::FILES.private_dir_mode;
                    let _ = std::fs::set_permissions(
                        entry.path(),
                        std::fs::Permissions::from_mode(mode),
                    );
                }
            }
        }
    }

    fn free_loopback_addr() -> Result<SocketAddr> {
        Ok(UdpSocket::bind((FX.live.loopback, 0))?.local_addr()?)
    }

    fn open_window(
        cx: &mut HeadlessAppContext,
        handle: EngineHandle,
    ) -> Result<(AnyWindowHandle, Entity<AppView>)> {
        let opening = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(FX.windows.default.width), px(FX.windows.default.height)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| AppView::new(handle, window, cx)),
            )
        });
        cx.run_until_parked();
        ready(opening).context("opening the window")?
    }

    pub fn run(out: &Path) -> Result<()> {
        std::fs::create_dir_all(out)?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?;
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
        let dirs = [tmp.path().join("a"), tmp.path().join("b")];
        let mut ids = Vec::new();
        for dir in &dirs {
            ids.push(host_id(&DataLayout::new(dir).load_or_create_secret_key()?));
        }
        let runtimes = Runtimes(dirs.to_vec());
        let addrs = [free_loopback_addr()?, free_loopback_addr()?];
        // The machine's own settings, as the app resolves them, so overrides apply.
        let settings =
            evy_host::config::Settings::resolve(&evy_host::config::Environment::from_process())?;
        let config = |me: usize, name: &str, runtime: RuntimeKind| {
            let other = 1 - me;
            let mut c = HostConfig::new(name, &dirs[me]).with_settings(settings.clone());
            c.runtime = Some(runtime);
            c.no_relay = true;
            c.sync_bind = Some(addrs[me]);
            c.runtime_installs =
                Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join(&FX.live.installs_dir));
            c.peers = vec![ids[other].clone()];
            c.peer_addrs.insert(ids[other].clone(), vec![addrs[other]]);
            c
        };
        let handles = {
            let _enter = rt.enter();
            [
                Engine::start(config(0, "A", RuntimeKind::Pi))?,
                Engine::start(config(1, "B", RuntimeKind::Hermes))?,
            ]
        };

        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(gpui_kit::assets::Assets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.update(evy_desktop::init);
        let mut hosts = Vec::new();
        for (handle, name) in handles.into_iter().zip(["A", "B"]) {
            let commands = handle.commands.clone();
            let snapshot = handle.snapshot.clone();
            let (window, app) = open_window(&mut cx, handle)?;
            hosts.push(Live {
                name,
                window,
                app,
                commands,
                snapshot,
            });
        }
        let [a, b] = <[Live; 2]>::try_from(hosts).map_err(|_| anyhow!("two hosts"))?;

        let result = scenes(&mut cx, &a, &b, out);

        // Quit both through the app's own path (Shutdown, wait for `done`), then check that no
        // runtime process is left.
        for host in [&a, &b] {
            let app = host.app.clone();
            cx.update(|cx| app.update(cx, |a, cx| a.begin_shutdown(cx)));
        }
        let finished = |cx: &mut HeadlessAppContext| {
            [&a, &b].iter().all(|h| {
                let app = h.app.clone();
                cx.update(|cx| app.read(cx).shutdown_state()) == ShutdownState::Finished
            })
        };
        wait(&mut cx, "both hosts shut down", T.shutdown(), finished)?;
        drop(a.commands);
        drop(b.commands);
        let left = runtimes.left();
        if !left.is_empty() {
            bail!("runtime processes left after shutdown: {left:?}");
        }
        println!("screenshots: no runtime process left");
        result
    }

    fn scenes(cx: &mut HeadlessAppContext, a: &Live, b: &Live, out: &Path) -> Result<()> {
        wait(cx, "A ready on Pi", T.live(), |_| {
            a.ready_on(RuntimeKind::Pi)
        })?;
        wait(cx, "B ready on Hermes", T.live(), |_| {
            b.ready_on(RuntimeKind::Hermes)
        })?;
        wait(cx, "A and B connected", T.sync(), |_| {
            a.connected() && b.connected()
        })?;

        // 01: a real reply on Pi, in a new chat.
        a.type_and_send(cx, &RECALL.plant)?;
        wait(cx, "A's new chat opened", T.timeout(), |cx| {
            a.open_conversation(cx).is_some()
        })?;
        let conv = a.open_conversation(cx).expect("checked");
        wait(cx, "Pi's reply", T.live(), |cx| {
            a.saved_replies(cx) == 1 && a.ready_on(RuntimeKind::Pi)
        })?;
        a.capture(cx, &out.join("01-pi-reply.png"))?;

        // 02: switching to Hermes (caught mid-switch when possible).
        a.commands
            .send(Command::SwitchRuntime(RuntimeKind::Hermes))?;
        // Prefer the Start step (Pi stopping, Hermes starting); Prepare is over in ~0.1 s.
        wait(cx, "the switch to show", T.timeout(), |_| {
            a.snap()
                .switch
                .is_some_and(|s| matches!(s.step, SwitchStep::Start | SwitchStep::Commit))
                || a.ready_on(RuntimeKind::Hermes)
        })?;
        let caught = a.snap().switch.map(|s| s.step);
        println!("screenshots: switch step at capture: {caught:?}");
        a.capture(cx, &out.join("02-switching.png"))?;

        // 03: the same chat continues on Hermes and recalls the code.
        wait(cx, "A ready on Hermes", T.live(), |_| {
            a.ready_on(RuntimeKind::Hermes)
        })?;
        a.type_and_send(cx, &RECALL.ask)?;
        wait(cx, "Hermes's reply", T.live(), |cx| {
            a.saved_replies(cx) == 2 && a.ready_on(RuntimeKind::Hermes)
        })?;
        let replies = a.replies(cx).expect("checked");
        println!(
            "screenshots: Hermes replied {:?} (runtimes {:?})",
            replies[1].text,
            replies.iter().map(|r| r.runtime).collect::<Vec<_>>()
        );
        if replies[1].runtime != RuntimeKind::Hermes || !replies[1].text.contains(&RECALL.code) {
            bail!(
                "Hermes did not recall the code: {:?} ({})",
                replies[1].text,
                replies[1].runtime
            );
        }
        a.capture(cx, &out.join("03-hermes-continues.png"))?;

        // 04: the debug panel with real runtime, model, peer, store and log data.
        wait(cx, "store counts and model status", T.timeout(), |_| {
            let s = a.snap();
            s.counts.turns == 2 && s.model.runner.is_some()
        })?;
        a.set_debug_open(cx, true);
        a.capture(cx, &out.join("04-debug-panel.png"))?;
        // The sections scroll: model and peers, then store, switch and the log, in two more shots.
        a.scroll_debug_sections(cx, 560.)?;
        a.capture(cx, &out.join("04b-debug-panel-scrolled.png"))?;
        a.scroll_debug_sections(cx, 2000.)?;
        a.capture(cx, &out.join("04c-debug-panel-bottom.png"))?;
        a.set_debug_open(cx, false);

        // 05 + 06: B (Hermes) continues the synced chat; A shows B's reply tagged with its origin.
        wait(cx, "B lists the chat", T.sync(), |cx| {
            b.listed_turns(cx, &conv) == 2
        })?;
        b.open(cx, &conv)?;
        wait(cx, "B shows the synced replies", T.sync(), |cx| {
            b.saved_replies(cx) == 2
        })?;
        b.type_and_send(cx, "Thanks! Reply with exactly: noted")?;
        wait(cx, "B's reply", T.live(), |cx| {
            b.saved_replies(cx) == 3 && b.ready_on(RuntimeKind::Hermes)
        })?;
        // A's view asks again on the engine's (coalesced) `StoreChanged` after the sync.
        wait(cx, "A's chat shows B's reply", T.sync(), |cx| {
            a.saved_replies(cx) == 3
        })?;
        let replies = a.replies(cx).expect("checked");
        let from_b = &replies[2];
        if from_b.runtime != RuntimeKind::Hermes || from_b.from.is_none() {
            bail!(
                "A shows B's reply without its origin: {} from {:?}",
                from_b.runtime,
                from_b.from
            );
        }
        a.capture(cx, &out.join("05-host-a.png"))?;
        b.capture(cx, &out.join("06-host-b.png"))?;
        Ok(())
    }
}
