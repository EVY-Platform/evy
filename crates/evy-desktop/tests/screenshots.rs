//! Offscreen PNGs (`harness = false`): renders the real views from fixture state with GPUI's
//! offscreen renderer (no window server capture, so no Screen Recording permission) and writes them
//! in `target/screenshots/`.
//!
//! Run: `cargo test -p evy-desktop --test screenshots`. Exits non-zero if any capture fails, has the
//! wrong size or shows too few colours to hold any text ([`png::save`]).

#![expect(clippy::unwrap_used, reason = "test code")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result, anyhow, ensure};
use evy_contracts::installs::Source;
use evy_contracts::record::{ConversationBody, RecordBody, RecordKind, SteeringMessage, TurnBody};
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::schedule::Occurrence;
use evy_desktop::app_view::AppView;
use evy_host::acp::AgentInfo;
use evy_host::api::{
    ActiveTurn, ApprovalKind, AuditOutcome, AuditView, ChunkKind, Command, Event, GrantView,
    HostSnapshot, MissedSchedule, ModelState, PeerPath, PeerPathKind, PeerState, PeerStatus,
    PromptRefusal, RuntimeState, ScheduleRank, SwitchStatus, SwitchStep, ToolStatus, ToolView,
};
use evy_host::engine::EngineHandle;
use evy_host::fresh::now_ms;
use evy_host::host_rank::HostRankSample;
use evy_host::log::{LogLevel, LogLine};
use evy_host::runtime::RuntimeDescription;
use evy_host::store::Store;
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, HeadlessAppContext, Pixels, WindowBounds,
    WindowOptions, px, size,
};
use gpui_kit::test::TestWindowExt as _;
use tokio::sync::{mpsc, oneshot, watch};

#[path = "screenshots/approvals.rs"]
mod approvals;
#[path = "support/history.rs"]
mod history_support;
use history_support::FakeHistory;
#[path = "support/png.rs"]
mod png;
#[path = "support/prompts.rs"]
mod prompts;
use prompts::waiting;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    ids: Ids,
    windows: Windows,
    /// Fewer distinct colours than this means nothing was drawn: smoothed text alone gives every
    /// scene hundreds, an empty window or bare panels a handful.
    min_colours: usize,
    host_rank: HostRankSample,
    debug_scroll_to_end: f32,
    /// Far enough down the debug panel that its Tools section is in view.
    debug_scroll_to_tools: f32,
    peer_direct_addr: String,
    log_lines: LogLines,
    model: String,
    install: InstallTexts,
}

/// What the status line shows while Ollama is installed, and after the install failed.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallTexts {
    step: String,
    failed: String,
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

fn main() {
    let out_dir = screenshots_dir();
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("screenshots: cannot create {}: {e}", out_dir.display());
        std::process::exit(1);
    }
    let default = &FX.windows.default;
    let scenes: [(&str, SceneFn, &WindowSize); 17] = [
        ("empty", scene_empty, default),
        ("streaming", scene_streaming, default),
        ("queued", scene_queued, default),
        ("queued-no-steering", scene_queued_no_steering, default),
        ("steered", scene_steered, default),
        ("reply-elsewhere", scene_reply_elsewhere, default),
        ("switching", scene_switching, default),
        (
            "fullscreen-debug",
            scene_fullscreen_debug,
            &FX.windows.fullscreen,
        ),
        ("scheduling", scene_scheduling, default),
        ("hermes-long-diff", approvals::scene_hermes_diff, default),
        ("multiple-options", approvals::scene_options, default),
        (
            "narrow-window",
            approvals::scene_options,
            &FX.windows.narrow,
        ),
        (
            "background-schedule-opened",
            approvals::scene_background_opened,
            default,
        ),
        ("permissions-panel", scene_permissions_panel, default),
        ("installing-ollama", scene_installing_ollama, default),
        (
            "ollama-install-failed",
            scene_ollama_install_failed,
            default,
        ),
        ("debug-tools", scene_debug_tools, &FX.windows.fullscreen),
    ];
    let mut failed = 0;
    for (name, build, window) in scenes {
        let path = out_dir.join(format!("{name}.png"));
        match capture(build, window.width, window.height, &path) {
            Ok((pw, ph)) => println!("screenshots: wrote {} ({pw}x{ph})", path.display()),
            Err(e) => {
                failed += 1;
                eprintln!("screenshots: {name} failed: {e:#}");
            }
        }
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

type SceneFn = fn(&mut Scene) -> Result<()>;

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
                    .update(cx, |chat, cx| chat.open(Some(id), window, cx));
            });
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
            message_id: Some(format!("{conversation}-message")),
            user_text: user.into(),
            runtime,
            scheduled: false,
            title: evy_contracts::record::title_from_prompt(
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
        commands: evy_host::api::Commands::new(commands_tx),
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };

    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui::Point::default(),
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
    let viewport = scene
        .cx
        .update_window(scene.window, |_, window, _| window.viewport_size())?;
    ensure!(
        viewport == size(px(w), px(h)),
        "the window is {viewport:?}, not {w}x{h}"
    );
    png::save(&mut scene.cx, scene.window, path, FX.min_colours)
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

fn base_snapshot(store: &Store) -> HostSnapshot {
    let mut s = HostSnapshot::new(
        me(),
        "A",
        "/Users/me/Library/Application Support/EVY/a",
        RuntimeKind::Pi,
    );
    s.runtime.state = RuntimeState::Ready;
    s.refuses = None;
    s.model.state = ModelState::Ready;
    s.counts = store.counts().unwrap();
    s
}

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
        capabilities:
            r#"{"loadSession":true,"sessionCapabilities":{"close":{},"delete":{},"list":{}}}"#
                .parse()
                .expect("valid JSON"),
        advertised: RuntimeKind::Pi.features(),
    });
    s.runtime.session_id = Some("evy-0193b6f1-02aa-7c3d-8e4f-a1b2c3d4e5f6".into());
    s.runtime.context_used = Some(3_412);
    s.runtime.context_size = Some(65_536);
    s.runtime.last_turn_ms = Some(2_380);
    s.runtime.restart_count = 0;
    s.runtime.started_at_ms = Some(now - 14 * 60_000);
    s.model.managed = true;
    s.model.version = Some("0.40.21".into());
    s.model.source = Some(Source::Found);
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
    s.cursors = store.cursors().unwrap();
    s.counts = store.counts().unwrap();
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

#[expect(
    clippy::too_many_arguments,
    reason = "a test helper that spells out every column of a turn"
)]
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
        steering: Vec::new(),
        scheduled: None,
        started_at_ms: at - 2_000,
        completed_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Turn, &id, body.to_value())
        .expect("append turn");
}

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

#[expect(
    clippy::unnecessary_wraps,
    reason = "has the signature every scene function shares"
)]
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
            message_id: None,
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
        message_id: None,
        title: evy_contracts::record::title_from_prompt(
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
        activity: ToolView {
            id: "call-one".into(),
            title: Some("Read current time".into()),
            status: ToolStatus::Completed,
        },
    });
    scene.send(Event::Chunk {
        conversation_id: conversation.into(),
        kind: ChunkKind::Message,
        text: "Which country has the longest coastline?".into(),
    });
    Ok(())
}

fn scene_streaming(scene: &mut Scene) -> Result<()> {
    let chunks = [
        "Your booking code is ",
        "**ZX-4471**. Show it at the ",
        "gate together with",
    ];
    let prompt = "And what was my booking code again?";
    replying(scene, RuntimeKind::Pi, prompt, &chunks)
}

/// `runtime` is part way through its reply to `prompt` in the open chat.
fn replying(scene: &mut Scene, runtime: RuntimeKind, prompt: &str, chunks: &[&str]) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = runtime;
        s.runtime.kind = runtime;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: ferry().into(),
            message_id: None,
            runtime,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 1_200,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.stream(ferry(), prompt, runtime, chunks);
    Ok(())
}

/// Two messages wait under the reply in progress, and one in a new chat that only the sidebar lists.
fn scene_queued(scene: &mut Scene) -> Result<()> {
    scene_streaming(scene)?;
    scene.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", ferry(), "Then remind me an hour before boarding"),
            waiting("m2", "new-chat", "Find a pharmacy open on Sunday"),
            waiting(
                "m3",
                ferry(),
                "And check whether the 07:30 ferry still leaves from gate E7, because last time \
                 it had moved and I nearly missed it",
            ),
        ];
    });
    Ok(())
}

/// Hermes replies and cannot take a correction: the first of the two waiting messages says so.
fn scene_queued_no_steering(scene: &mut Scene) -> Result<()> {
    let chunks = ["Take the **08:00** ferry on Saturday and start with"];
    let prompt = "Plan a weekend on Aegina";
    replying(scene, RuntimeKind::Hermes, prompt, &chunks)?;
    scene.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", ferry(), "Make it Hydra instead"),
            waiting("m2", ferry(), "And leave Sunday evening free"),
        ];
    });
    Ok(())
}

/// The reply in progress took one waiting message and carries on below it. The other still waits.
fn scene_steered(scene: &mut Scene) -> Result<()> {
    scene_queued(scene)?;
    scene.cx.run_until_parked();
    scene.send(Event::PromptSteered {
        message_id: "m1".into(),
        turn_id: format!("{}-streaming", ferry()),
        message: SteeringMessage {
            text: "Then remind me an hour before boarding".into(),
            reply_bytes: "Your booking code is **ZX-4471**. Show it at the gate together with"
                .len(),
            tool_calls: 0,
        },
    });
    scene.send(Event::Chunk {
        conversation_id: ferry().into(),
        kind: ChunkKind::Message,
        text: " your ID. I'll remind you at **06:30**, an hour before".into(),
    });
    scene.set_snapshot(|s| s.waiting.retain(|prompt| prompt.message_id != "m1"));
    Ok(())
}

/// The first reply of a new chat streams while I read another chat: the composer offers "Show reply"
/// (the way back to it and its Stop button), and the sidebar lists that chat.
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
            message_id: None,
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

fn scene_switching(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = RuntimeKind::Pi;
        s.runtime = evy_host::api::RuntimeStatus::new(RuntimeKind::Hermes);
        s.runtime.state = RuntimeState::Starting;
        s.refuses = Some(PromptRefusal::Switching {
            to: RuntimeKind::Hermes,
        });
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
    let app = scene.app.clone();
    scene.cx.update_window(scene.window, |_, window, cx| {
        let composer = app.read(cx).chat().read(cx).composer().clone();
        composer.update(cx, |state, cx| {
            state.set_value("Remind me of the code on Friday morning", window, cx);
        });
    })?;
    Ok(())
}

/// Native full screen on a 16" `MacBook` Pro (1728×1117) with the debug panel open.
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

/// First start on a computer without Ollama: the status line names the install step.
fn scene_installing_ollama(scene: &mut Scene) -> Result<()> {
    show_model_state(
        scene,
        ModelState::Installing {
            step: FX.install.step.clone(),
        },
    )
}

/// The install failed: the status line says why and when EVY tries again.
fn scene_ollama_install_failed(scene: &mut Scene) -> Result<()> {
    show_model_state(scene, ModelState::Failed(FX.install.failed.clone()))
}

/// Publishes the snapshot with the model in `state`. With no app watching it, the scene fails.
fn show_model_state(scene: &Scene, state: ModelState) -> Result<()> {
    let mut snapshot = scene.snapshot.borrow().clone();
    snapshot.model.state = state;
    scene
        .snapshot
        .send(snapshot)
        .map_err(|e| anyhow!("no app is watching the snapshot: {e}"))
}

/// The debug panel from its top, where the Tools section lists each purpose and its tool.
fn scene_debug_tools(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 4);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.model.source = Some(Source::InstalledByEvy);
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.open_debug();
    scene.cx.update_window(scene.window, |_, window, cx| {
        window.render_frame(cx);
        let to_tools =
            gpui::ScrollDelta::Pixels(gpui::point(Pixels::ZERO, px(FX.debug_scroll_to_tools)));
        window.scroll("debug-sections", to_tools, cx);
    })?;
    Ok(())
}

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
            AuditOutcome::Revoked,
            "bank balance",
            "I withdrew EVY's access to my bank balance.",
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
