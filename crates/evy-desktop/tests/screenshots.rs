//! Offscreen PNGs (`harness = false`): renders the real views with `HeadlessAppContext` +
//! `capture_screenshot` (GPUI's offscreen Metal renderer; no window server capture, so no Screen
//! Recording permission) from fixture state, and writes
//! `target/screenshots/{empty,streaming,debug-open,switching,fullscreen-debug}.png`.
//!
//! Run: `cargo test -p evy-desktop --test screenshots`. Exits non-zero if any capture fails.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use evy_desktop::app_view::AppView;
use evy_host::acp::AgentInfo;
use evy_host::api::{
    ActiveTurn, ChunkKind, Command, Event, HostSnapshot, LogLevel, LogLine, ModelState, PeerPath,
    PeerPathKind, PeerState, PeerStatus, RuntimeState, SwitchStatus, SwitchStep,
};
use evy_host::engine::EngineHandle;
use evy_host::record::{ConversationBody, RecordBody, RecordKind, TurnBody, now_ms};
use evy_host::runtime::{RuntimeDescription, RuntimeKind};
use evy_host::store::Store;
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, HeadlessAppContext, WindowBounds,
    WindowOptions, px, size,
};
use gpui_kit::test::TestWindowExt as _;
use tokio::sync::{mpsc, oneshot, watch};

const ME: &str = "7f3a9c2e51d84b06a1e2f9c3d4b5a6978e1f2a3b4c5d6e7f8091a2b3c4d5e6f7";
const PEER: &str = "c41d0e9b2a7f4c3e8d1b6a5f9e2c7d40b1a2c3d4e5f60718293a4b5c6d7e8f90";
const FERRY: &str = "0193b6f0-7c1e-7a42-9d3e-5f6a7b8c9d01";

fn main() {
    let out_dir = screenshots_dir();
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("screenshots: cannot create {}: {e}", out_dir.display());
        std::process::exit(1);
    }
    let scenes: [(&str, SceneFn, (f32, f32)); 5] = [
        ("empty", scene_empty, (1280., 800.)),
        ("streaming", scene_streaming, (1280., 800.)),
        ("debug-open", scene_debug_open, (1280., 800.)),
        ("switching", scene_switching, (1280., 800.)),
        ("fullscreen-debug", scene_fullscreen_debug, (1728., 1117.)),
    ];
    let mut failed = 0;
    for (name, build, (w, h)) in scenes {
        let path = out_dir.join(format!("{name}.png"));
        match capture(build, w, h, &path) {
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

/// Builds a scene's fixture state on top of the open window.
type SceneFn = fn(&mut Scene) -> Result<()>;

/// Everything a scene can poke: the open window, the root view, and the fabricated engine ends.
struct Scene {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    app: Entity<AppView>,
    events: mpsc::UnboundedSender<Event>,
    snapshot: watch::Sender<HostSnapshot>,
    store: Arc<Store>,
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

    fn stream(&self, conversation: &str, user: &str, runtime: RuntimeKind, chunks: &[&str]) {
        self.send(Event::TurnStarted {
            conversation_id: conversation.into(),
            user_text: user.into(),
            runtime,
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
    let store = Arc::new(Store::open(&dir.path().join("evy.db"))?);
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (snapshot_tx, snapshot_rx) = watch::channel(base_snapshot(&store));
    let (done_tx, done_rx) = oneshot::channel();
    let handle = EngineHandle {
        commands: commands_tx,
        events: events_rx,
        snapshot: snapshot_rx,
        store: store.clone(),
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
        _commands: commands_rx,
        _done: done_tx,
        _dir: dir,
    };
    build(&mut scene)?;
    scene.cx.run_until_parked();
    // Two frames: the message list measures rows on the first and settles at the tail on the next.
    for _ in 0..2 {
        scene
            .cx
            .update_window(scene.window, |_, window, cx| window.render_frame(cx))?;
        scene.cx.run_until_parked();
    }
    let image = scene
        .cx
        .capture_screenshot(scene.window)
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
        ME,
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
    s.runtime.description = Some(RuntimeDescription {
        kind: RuntimeKind::Pi,
        image: "evy-runtime-pi:1.8.0-69377cb5".into(),
        container: "evy-7f3a9c2e-pi".into(),
        session_cwd: "/workspace".into(),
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
    let mut peer = PeerStatus::new(PEER);
    peer.name = Some("B".into());
    peer.state = PeerState::Connected;
    peer.path = Some(PeerPath {
        kind: PeerPathKind::Direct,
        addr: "127.0.0.1:53214".into(),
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
        model: "qwen3.5:2b-mlx".into(),
        user_text: user.into(),
        assistant_text: reply.into(),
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
        add_conversation(store, ME, &id, title, now - ago);
    }
    add_conversation(store, ME, FERRY, "Ferry to Naxos on Friday", now - 40 * min);
    let turns: [(&str, &str, &str, RuntimeKind, &str); 4] = [
        (
            ME,
            "My ferry booking code is ZX-4471. Can you keep it for Friday?",
            "Got it. Your ferry booking code is **ZX-4471**. I'll have it ready on Friday.",
            RuntimeKind::Pi,
            "",
        ),
        (
            PEER,
            "What time should I leave for the port?",
            "The 07:30 ferry starts boarding about 30 minutes before departure. Leaving home by \
             **06:40** leaves time for:\n\n- the 20-minute drive to Piraeus\n- parking and a coffee\n\
             - boarding by 07:00",
            RuntimeKind::Hermes,
            "",
        ),
        (
            ME,
            "Can you write a short packing list?",
            "Here is a light list for a day trip:\n\n1. Passport or ID and the booking code `ZX-4471`\n\
             2. Sunscreen, hat and sunglasses\n3. A refillable water bottle\n4. Swimsuit and a \
             small towel\n5. Phone charger",
            RuntimeKind::Pi,
            "",
        ),
        (
            ME,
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
            FERRY,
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
        (
            LogLevel::Info,
            "sync",
            "endpoint bound on 127.0.0.1:53201, [::1]:53202",
        ),
        (
            LogLevel::Info,
            "model",
            "ollama 0.40.21 already running at http://127.0.0.1:11434",
        ),
        (
            LogLevel::Info,
            "model",
            "qwen3.5:2b-mlx present (runner mlx, context 65536)",
        ),
        (
            LogLevel::Info,
            "pi",
            "image evy-runtime-pi:1.8.0-69377cb5 present",
        ),
        (LogLevel::Info, "pi", "starting container evy-7f3a9c2e-pi"),
        (
            LogLevel::Info,
            "acp",
            "initialize: pi-acp 0.4.2, protocol 1 (312 ms)",
        ),
        (LogLevel::Info, "engine", "runtime pi ready"),
        (
            LogLevel::Info,
            "sync",
            "peer c41d0e9b connected (direct 127.0.0.1:53214)",
        ),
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

/// A reply streaming below stored turns (one of them synced from host B, answered by Hermes).
fn scene_streaming(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            conversation_id: FERRY.into(),
            runtime: RuntimeKind::Pi,
            user_text: "And what was my booking code again?".into(),
            started_at_ms: now_ms() - 1_200,
            cancelling: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(FERRY)?;
    scene.stream(
        FERRY,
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

/// Debug panel open next to a finished conversation.
fn scene_debug_open(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 3);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| *s = snapshot);
    scene.send(Event::StoreChanged);
    log_lines(scene);
    scene.cx.run_until_parked();
    scene.open_conversation(FERRY)?;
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
    scene.open_conversation(FERRY)?;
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
    scene.open_conversation(FERRY)?;
    scene.open_debug();
    Ok(())
}
