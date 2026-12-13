//! `#[gpui::test]` view tests. The root view gets fabricated `EngineHandle` parts (channels, a
//! snapshot watch, a `done` oneshot); there is no engine. Saved chats come from a fake history
//! responder (`support/history.rs`) that the test seeds through a temp `Store` and can hold, fail
//! or release request by request.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use evy_desktop::FitScreen;
use evy_desktop::app_view::{AppView, ShutdownState};
use evy_desktop::chat_view::Row;
use evy_desktop::settings::{DesktopSettings, LayoutSettings, desktop};
use evy_host::api::{
    ChunkKind, Command, Event, HostSnapshot, LogLevel, LogLine, ModelState, PeerState, PeerStatus,
    RuntimeState, SwitchStatus, SwitchStep,
};
use evy_host::engine::EngineHandle;
use evy_host::record::{ConversationBody, RecordBody, RecordKind, TurnBody};
use evy_host::runtime::RuntimeKind;
use evy_host::store::Store;
use gpui::{
    AnyView, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point,
    px,
};
use gpui_kit::base::TextSelection;
use gpui_kit::component::Root;
use gpui_kit::test::{ClickOptions, TestWindowExt as _};
use tokio::sync::{mpsc, oneshot, watch};

#[path = "support/history.rs"]
mod history_support;
use history_support::{Asked, FakeHistory};

/// Test data: host ids, shutdown timings, pointer positions and settings overrides
/// (`config/fixtures/desktop/views.json`).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    hosts: Hosts,
    shutdown: ShutdownTimes,
    debug_scroll: Offset,
    double_click: DoubleClicks,
    /// Merged into the packaged `theme` section.
    theme_override: serde_json::Value,
    /// Bindings placed before the packaged ones.
    remapped_keys: RemappedKeys,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemappedKeys {
    new_chat: String,
    toggle_debug_panel: String,
    /// What the failed-runtime notice prints for `toggle_debug_panel`.
    debug_hint: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    me: String,
    peer: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ShutdownTimes {
    before_hard_cap_ms: u64,
    past_hard_cap_ms: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Offset {
    x: f32,
    y: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct At {
    x: f32,
    y: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BottomAt {
    x: f32,
    bottom_inset: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DoubleClicks {
    sidebar_titlebar: At,
    chat_header_left: At,
    chat_header_right: At,
    sidebar_blank: BottomAt,
    chat_canvas_empty: At,
    chat_canvas_with_reply: At,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/desktop/views.json")).unwrap()
});

fn me() -> &'static str {
    &FX.hosts.me
}

fn peer() -> &'static str {
    &FX.hosts.peer
}

fn at(p: &At) -> gpui::Point<gpui::Pixels> {
    point(px(p.x), px(p.y))
}

struct Harness {
    commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
    snapshot: watch::Sender<HostSnapshot>,
    done: Option<oneshot::Sender<()>>,
    store: Arc<Store>,
    history: FakeHistory,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn send(&self, event: Event) {
        self.events.send(event).unwrap();
    }

    /// A prompt I sent was admitted as `turn_id` (the id it is saved and finished under).
    fn start_user_turn(
        &self,
        conversation_id: &str,
        turn_id: &str,
        text: &str,
        runtime: RuntimeKind,
    ) {
        self.send(Event::TurnStarted {
            conversation_id: conversation_id.into(),
            turn_id: turn_id.into(),
            user_text: text.into(),
            runtime,
            scheduled: false,
            title: evy_host::record::title_from_prompt(
                text,
                evy_host::config::Settings::defaults()
                    .engine()
                    .limits
                    .title_chars,
            ),
        });
    }

    fn commands(&mut self) -> Vec<Command> {
        let mut out = Vec::new();
        while let Ok(c) = self.commands.try_recv() {
            out.push(c);
        }
        out
    }

    fn set_snapshot(&self, f: impl FnOnce(&mut HostSnapshot)) {
        self.snapshot.send_modify(f);
    }
}

fn ready_snapshot() -> HostSnapshot {
    let mut s = HostSnapshot::new(me(), "A", "/tmp/evy-a", RuntimeKind::Pi);
    s.runtime.state = RuntimeState::Ready;
    s.model.state = ModelState::Ready;
    let mut peer = PeerStatus::new(peer());
    peer.name = Some("B".into());
    peer.state = PeerState::Connected;
    s.peers = vec![peer];
    s
}

fn open_app(
    cx: &mut TestAppContext,
    snapshot: HostSnapshot,
) -> (Entity<AppView>, &mut VisualTestContext, Harness) {
    open_app_with_fit_probe(cx, snapshot, None)
}

/// The packaged settings with `adjust` applied, validated and kept for the test's lifetime.
fn settings_with(adjust: impl FnOnce(&mut serde_json::Value)) -> &'static DesktopSettings {
    let mut doc: serde_json::Value =
        serde_json::from_str(evy_desktop::settings::DESKTOP_JSON).unwrap();
    adjust(&mut doc);
    let settings = DesktopSettings::parse(&doc.to_string()).unwrap();
    settings.validate().unwrap();
    Box::leak(Box::new(settings))
}

/// Merge `patch` into `doc`, object by object.
fn merge(doc: &mut serde_json::Value, patch: &serde_json::Value) {
    match (doc, patch) {
        (serde_json::Value::Object(doc), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge(
                    doc.entry(key.clone()).or_insert(serde_json::Value::Null),
                    value,
                );
            }
        }
        (doc, patch) => *doc = patch.clone(),
    }
}

fn open_app_with<'a>(
    cx: &'a mut TestAppContext,
    snapshot: HostSnapshot,
    settings: &'static DesktopSettings,
) -> (Entity<AppView>, &'a mut VisualTestContext, Harness) {
    open_app_with_settings(cx, snapshot, None, settings)
}

struct FitProbe {
    view: Entity<AppView>,
    requests: Rc<Cell<usize>>,
}

impl Render for FitProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let requests = self.requests.clone();
        div()
            .size_full()
            .capture_action(move |_: &FitScreen, _, cx| {
                requests.set(requests.get() + 1);
                // GPUI's test window panics on native zoom.
                cx.stop_propagation();
            })
            .child(self.view.clone())
    }
}

fn open_app_with_fit_probe(
    cx: &mut TestAppContext,
    snapshot: HostSnapshot,
    fit_requests: Option<Rc<Cell<usize>>>,
) -> (Entity<AppView>, &mut VisualTestContext, Harness) {
    open_app_with_settings(cx, snapshot, fit_requests, desktop())
}

fn open_app_with_settings<'a>(
    cx: &'a mut TestAppContext,
    snapshot: HostSnapshot,
    fit_requests: Option<Rc<Cell<usize>>>,
    settings: &'static DesktopSettings,
) -> (Entity<AppView>, &'a mut VisualTestContext, Harness) {
    open_app_inner(cx, snapshot, fit_requests, settings, false)
}

/// Like [`open_app`], with the history responder holding every request from the start.
fn open_app_holding_history(
    cx: &mut TestAppContext,
    snapshot: HostSnapshot,
) -> (Entity<AppView>, &mut VisualTestContext, Harness) {
    open_app_inner(cx, snapshot, None, desktop(), true)
}

fn open_app_inner<'a>(
    cx: &'a mut TestAppContext,
    snapshot: HostSnapshot,
    fit_requests: Option<Rc<Cell<usize>>>,
    settings: &'static DesktopSettings,
    hold_history: bool,
) -> (Entity<AppView>, &'a mut VisualTestContext, Harness) {
    cx.update(|cx| evy_desktop::init_with(settings, cx));
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        Store::open(
            &dir.path().join("evy.db"),
            &evy_host::config::Settings::defaults().engine().store,
        )
        .unwrap(),
    );
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let (done_tx, done_rx) = oneshot::channel();
    let (history_tx, history) = FakeHistory::start(store.clone(), cx.foreground_executor());
    if hold_history {
        history.hold();
    }
    let handle = EngineHandle {
        commands: commands_tx,
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    let mut app = None;
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(handle, window, cx));
        app = Some(view.clone());
        let child: AnyView = match fit_requests {
            Some(requests) => cx.new(|_| FitProbe { view, requests }).into(),
            None => view.into(),
        };
        Root::new(child, window, cx)
    });
    vcx.run_until_parked();
    let fixture = Harness {
        commands: commands_rx,
        events: events_tx,
        snapshot: snapshot_tx,
        done: Some(done_tx),
        store,
        history,
        _dir: dir,
    };
    (app.unwrap(), vcx, fixture)
}

fn add_conversation(store: &Store, origin: &str, id: &str, title: &str, at: i64) {
    let body = RecordBody::Conversation(ConversationBody {
        id: id.into(),
        title: title.into(),
        created_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Conversation, id, body.to_value())
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn add_turn(
    store: &Store,
    origin: &str,
    conversation: &str,
    id: &str,
    user: &str,
    reply: &str,
    runtime: RuntimeKind,
    at: i64,
) {
    let body = RecordBody::Turn(TurnBody {
        id: id.into(),
        conversation_id: conversation.into(),
        parent_turn_id: None,
        runtime,
        model: ready_snapshot().model.model,
        user_text: user.into(),
        assistant_text: reply.into(),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: at - 500,
        completed_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Turn, id, body.to_value())
        .unwrap();
}

fn rows(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<Row> {
    app.read_with(cx, |app, cx| app.chat().read(cx).rows().to_vec())
}

fn composer_text(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    app.read_with(cx, |app, cx| {
        app.chat().read(cx).composer().read(cx).value().to_string()
    })
}

fn open_conversation(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<String> {
    app.read_with(cx, |app, cx| {
        app.chat().read(cx).open_conversation().map(str::to_string)
    })
}

fn click(cx: &mut VisualTestContext, id: &str) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| window.click(id, cx));
    cx.run_until_parked();
}

/// Short text summary of the rows, for readable assertions.
fn summary(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| match r {
            Row::Mine { text, .. } => format!("me: {text}"),
            Row::Reply {
                text,
                runtime,
                from,
                ..
            } => match from {
                Some(from) => format!("evy[{runtime} from {from}]: {text}"),
                None => format!("evy[{runtime}]: {text}"),
            },
            Row::Streaming { text, .. } => format!("streaming: {text}"),
            Row::Notice { text, .. } => format!("notice: {text}"),
        })
        .collect()
}

#[gpui::test]
fn synced_turn_for_the_open_conversation_appears_once_above_the_streaming_reply(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "hi",
        "hello",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));

    cx.simulate_input("what next?");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "what next?".into()
        }]
    );
    fx.start_user_turn("c1", "t3", "what next?", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c1".into(),
        kind: ChunkKind::Message,
        text: "Let me".into(),
    });
    cx.run_until_parked();

    // A turn for the same conversation arrives from host B mid-stream.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    let expected = vec![
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "streaming: Let me",
    ];
    assert_eq!(summary(&rows(&app, cx)), expected);

    // A second StoreChanged (e.g. the sync cursor moved) changes nothing.
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), expected);

    // My turn commits; StoreChanged can arrive before TurnFinished. Still exactly once.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t3",
        "what next?",
        "Let me check.",
        RuntimeKind::Pi,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    let done = vec![
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "evy[Pi]: Let me check.",
    ];
    assert_eq!(summary(&rows(&app, cx)), done);
    fx.send(Event::TurnFinished {
        conversation_id: "c1".into(),
        turn_id: "t3".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), done);
}

#[gpui::test]
fn a_peer_rename_relabels_the_open_chat_without_rereading_it(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t1",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    let before = vec!["me: from b", "evy[Hermes from B]: answered on B"];
    assert_eq!(summary(&rows(&app, cx)), before);

    // A turn lands in the store without a StoreChanged: only a reread would show it.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2",
        "unseen",
        "not reread",
        RuntimeKind::Hermes,
        3_000,
    );
    // Peer counters move (an outbound sync, a dial retry): the rows stay as they are.
    fx.set_snapshot(|s| {
        s.peers[0].records_sent += 1;
        s.peers[0].last_error = Some("timed out".into());
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), before);

    // The peer's name changes: the tag follows, from the turns already loaded.
    fx.set_snapshot(|s| s.peers[0].name = Some("Laptop".into()));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: from b", "evy[Hermes from Laptop]: answered on B"]
    );
}

#[gpui::test]
fn quitting_sends_shutdown_and_the_window_stays_until_done_resolves(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes("cmd-q");
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Closing…");

    // Closing the window is refused while the engine shuts down, and Shutdown is not resent.
    assert!(!cx.simulate_close());
    cx.simulate_keystrokes("cmd-q");
    assert!(fx.commands().is_empty());
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );

    fx.done.take().unwrap().send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    assert!(cx.simulate_close());
}

#[gpui::test]
fn cmd_w_quits_like_cmd_q(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes("cmd-w");
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    drop(fx.done.take());
}

#[gpui::test]
fn closing_the_window_starts_shutdown_and_quits_after_the_hard_cap(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    assert!(!cx.simulate_close());
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    cx.executor()
        .advance_clock(Duration::from_millis(FX.shutdown.before_hard_cap_ms));
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    cx.executor()
        .advance_clock(Duration::from_millis(FX.shutdown.past_hard_cap_ms));
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    drop(fx.done.take());
}

#[gpui::test]
fn enter_sends_the_prompt_and_clears_the_composer(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("hello EVY");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "hello EVY".into()
        }]
    );
    assert_eq!(composer_text(&app, cx), "");

    // Whitespace only sends nothing.
    cx.simulate_input("   ");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
}

#[gpui::test]
fn shift_enter_adds_a_line(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("one");
    cx.simulate_keystrokes("shift-enter");
    cx.simulate_input("two");
    assert_eq!(composer_text(&app, cx), "one\ntwo");
    assert!(fx.commands().is_empty());
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "one\ntwo".into()
        }]
    );
}

#[gpui::test]
fn chunks_stream_into_the_active_reply_of_a_new_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("tell me a story");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t-new1", "tell me a story", RuntimeKind::Hermes);
    for t in ["Once ", "upon ", "a **time**"] {
        fx.send(Event::Chunk {
            conversation_id: "new1".into(),
            kind: ChunkKind::Message,
            text: t.into(),
        });
    }
    // Thoughts never leak into the reply text.
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Thought,
        text: "hmm".into(),
    });
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: tell me a story", "streaming: Once upon a **time**"]
    );
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), "tell me a story");

    // Chunks for another conversation are ignored by this reply.
    fx.send(Event::Chunk {
        conversation_id: "other".into(),
        kind: ChunkKind::Message,
        text: "nope".into(),
    });
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: tell me a story", "streaming: Once upon a **time**"]
    );
}

#[gpui::test]
fn many_chunks_concatenate_and_a_hidden_chat_keeps_its_stream(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "open", "Open chat", 1_000);
    add_turn(
        &fx.store,
        me(),
        "open",
        "t-open",
        "stored question",
        "stored answer",
        RuntimeKind::Pi,
        2_000,
    );
    add_conversation(&fx.store, me(), "hidden", "Hidden chat", 3_000);
    add_turn(
        &fx.store,
        me(),
        "hidden",
        "t-hidden",
        "earlier",
        "earlier reply",
        RuntimeKind::Hermes,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-open");

    let open_stored = vec!["me: stored question", "evy[Pi]: stored answer"];
    assert_eq!(summary(&rows(&app, cx)), open_stored);

    let mut expected = String::new();
    fx.start_user_turn("open", "t-open-reply", "stream this", RuntimeKind::Pi);
    for i in 0..48 {
        let chunk = format!("c{i:02}-");
        expected.push_str(&chunk);
        fx.send(Event::Chunk {
            conversation_id: "open".into(),
            kind: ChunkKind::Message,
            text: chunk,
        });
    }
    cx.run_until_parked();
    let got = rows(&app, cx);
    assert_eq!(
        got.iter()
            .filter(|r| matches!(r, Row::Streaming { .. }))
            .count(),
        1,
        "streaming reply must appear once: {got:?}"
    );
    assert_eq!(
        summary(&got),
        vec![
            "me: stored question".to_string(),
            "evy[Pi]: stored answer".to_string(),
            "me: stream this".to_string(),
            format!("streaming: {expected}"),
        ]
    );

    // The next turn belongs to a chat that is not open. Its chunks must not touch this one.
    let mut hidden = String::new();
    fx.start_user_turn(
        "hidden",
        "t-hidden-reply",
        "while you look elsewhere",
        RuntimeKind::Hermes,
    );
    for i in 0..48 {
        let chunk = format!("h{i:02}|");
        hidden.push_str(&chunk);
        fx.send(Event::Chunk {
            conversation_id: "hidden".into(),
            kind: ChunkKind::Message,
            text: chunk,
        });
    }
    fx.send(Event::Chunk {
        conversation_id: "open".into(),
        kind: ChunkKind::Message,
        text: "SHOULD-NOT-APPEAR".into(),
    });
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("open"));
    assert_eq!(summary(&rows(&app, cx)), open_stored);

    click(cx, "conversation-hidden");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("hidden"));
    let got = rows(&app, cx);
    assert_eq!(
        got.iter()
            .filter(|r| matches!(r, Row::Streaming { .. }))
            .count(),
        1,
        "hidden stream must appear once when opened: {got:?}"
    );
    assert_eq!(
        summary(&got),
        vec![
            "me: earlier".to_string(),
            "evy[Hermes]: earlier reply".to_string(),
            "me: while you look elsewhere".to_string(),
            format!("streaming: {hidden}"),
        ]
    );
}

#[gpui::test]
fn turn_finished_replaces_the_streaming_text_with_the_stored_turn(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("ping");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c9", "t9", "ping", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c9".into(),
        kind: ChunkKind::Message,
        text: "po".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);

    // The engine stores the final text (which may differ from what streamed), then finishes.
    add_conversation(&fx.store, me(), "c9", "ping", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c9",
        "t9",
        "ping",
        "pong",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "c9".into(),
        turn_id: "t9".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "evy[Pi]: pong"]);
    // The sidebar picked the new conversation up and selects it.
    app.read_with(cx, |a, cx| {
        let sidebar = a.sidebar().read(cx);
        assert_eq!(sidebar.conversations().len(), 1);
        assert_eq!(sidebar.selected(), Some("c9"));
    });
}

#[gpui::test]
fn a_late_finish_for_an_earlier_turn_keeps_the_current_stream(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("ping");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c9", "t-current", "ping", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c9".into(),
        kind: ChunkKind::Message,
        text: "po".into(),
    });
    cx.run_until_parked();
    // An earlier turn of the same chat finishes late: the stream is not that turn.
    fx.send(Event::TurnFinished {
        conversation_id: "c9".into(),
        turn_id: "t-earlier".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).is_replying()));
}

#[gpui::test]
fn a_failed_turn_shows_why_and_keeps_the_partial_reply(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("long one");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c2", "t-c2", "long one", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c2".into(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    fx.send(Event::TurnFailed {
        conversation_id: "c2".into(),
        error: "cancelled".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: long one",
            "streaming: Part",
            "notice: I stopped this reply."
        ]
    );
}

#[gpui::test]
fn stop_cancels_the_active_turn(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("go");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c3", "t-c3", "go", RuntimeKind::Pi);
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(evy_host::api::ActiveTurn {
            conversation_id: "c3".into(),
            runtime: RuntimeKind::Pi,
            user_text: "go".into(),
            started_at_ms: 0,
            cancelling: false,
            scheduled: false,
        });
    });
    cx.run_until_parked();
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);
}

#[gpui::test]
fn cmd_d_toggles_the_debug_panel(cx: &mut TestAppContext) {
    let (app, cx, _fx) = open_app(cx, ready_snapshot());
    assert!(!app.read_with(cx, |a, _| a.debug_open()));
    cx.simulate_keystrokes("cmd-d");
    assert!(app.read_with(cx, |a, _| a.debug_open()));
    cx.simulate_keystrokes("cmd-d");
    assert!(!app.read_with(cx, |a, _| a.debug_open()));
    // The header button does the same.
    click(cx, "toggle-debug");
    assert!(app.read_with(cx, |a, _| a.debug_open()));
}

#[gpui::test]
fn clicking_hermes_sends_switch_runtime(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    // The selected runtime is a no-op.
    click(cx, "runtime-pi");
    assert!(fx.commands().is_empty());
    click(cx, "runtime-hermes");
    assert_eq!(
        fx.commands(),
        vec![Command::SwitchRuntime(RuntimeKind::Hermes)]
    );
}

#[gpui::test]
fn the_composer_is_disabled_with_a_reason_unless_the_runtime_is_ready(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "building image…".into(),
    };
    let (app, cx, mut fx) = open_app(cx, preparing);
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };
    let r = reason(&app, cx).expect("disabled while preparing");
    assert!(r.contains("getting Pi ready"), "{r}");
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Preparing Pi: building image…");

    // Typing still works (a draft), but Enter does not send it.
    cx.simulate_input("draft");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert_eq!(composer_text(&app, cx), "draft");

    // A switch in progress explains itself.
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Drain,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    let r = reason(&app, cx).expect("disabled while switching");
    assert!(r.contains("Hermes"), "{r}");

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Failed {
            error: "container exited".into(),
        };
        s.switch = None;
    });
    cx.run_until_parked();
    assert!(reason(&app, cx).is_some());

    // Ready: the draft sends.
    fx.set_snapshot(|s| s.runtime.state = RuntimeState::Ready);
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    let model = ready_snapshot().model.model;
    assert_eq!(status.as_ref(), format!("Ready · {model}"));
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "draft".into()
        }]
    );
}

#[gpui::test]
fn new_chat_clears_the_selection(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "First", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "q",
        "a",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    assert_eq!(rows(&app, cx).len(), 2);

    click(cx, "new-chat");
    assert_eq!(open_conversation(&app, cx), None);
    assert!(rows(&app, cx).is_empty());
    app.read_with(cx, |a, cx| {
        assert_eq!(a.sidebar().read(cx).selected(), None);
        assert_eq!(a.chat().read(cx).title().as_ref(), "New chat");
    });
}

#[gpui::test]
fn the_window_asks_for_the_chat_list_before_the_runtime_is_ready(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "building image…".into(),
    };
    let (app, cx, fx) = open_app_holding_history(cx, preparing);
    // Asked at once; New chat stays empty and nothing else is read.
    assert_eq!(fx.history.held(), vec![Asked::List]);
    assert_eq!(open_conversation(&app, cx), None);
    // The window stays responsive while the reply is outstanding.
    cx.simulate_input("draft");
    assert_eq!(composer_text(&app, cx), "draft");
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    assert_eq!(fx.history.release(), Asked::List);
    cx.run_until_parked();
    app.read_with(cx, |a, cx| {
        let sidebar = a.sidebar().read(cx);
        assert_eq!(sidebar.conversations().len(), 1);
        assert_eq!(
            sidebar.selected(),
            None,
            "a list reply never selects a chat"
        );
    });
    assert_eq!(fx.history.take_asked(), vec![Asked::List]);
}

#[gpui::test]
fn store_changed_refreshes_the_sidebar(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let titles = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| {
            a.sidebar()
                .read(cx)
                .conversations()
                .iter()
                .map(|c| c.title.clone())
                .collect::<Vec<_>>()
        })
    };
    assert!(titles(&app, cx).is_empty());
    add_conversation(&fx.store, me(), "c1", "Older", 1_000);
    add_conversation(&fx.store, peer(), "c2", "Synced from B", 5_000);
    // Nothing changes until the engine says so.
    assert!(titles(&app, cx).is_empty());
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(titles(&app, cx), vec!["Synced from B", "Older"]);
}

#[gpui::test]
fn debug_panel_commands_and_log_cap(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes("cmd-d");

    click(cx, "restart-runtime");
    assert_eq!(fx.commands(), vec![Command::RestartRuntime]);

    click(cx, "copy-host-id");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(me())
    );

    // Add peer: a bad ID is refused with a reason; a good one is sent and the input clears.
    cx.update(|window, cx| {
        let delta = gpui::ScrollDelta::Pixels(gpui::point(
            gpui::px(FX.debug_scroll.x),
            gpui::px(FX.debug_scroll.y),
        ));
        window.scroll("debug-sections", delta, cx);
    });
    click(cx, "add-peer-input");
    cx.simulate_input("nope");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert!(
        app.read_with(cx, |a, cx| a.debug_panel().read(cx).peer_error())
            .is_some()
    );
    cx.simulate_keystrokes("cmd-a backspace");
    let id = "c3".repeat(32);
    cx.simulate_input(&id);
    click(cx, "add-peer");
    assert_eq!(fx.commands(), vec![Command::AddPeer(id)]);

    click(cx, &format!("remove-peer-{}", peer()));
    assert_eq!(fx.commands(), vec![Command::RemovePeer(peer().into())]);

    for i in 0..620 {
        fx.send(Event::Log(LogLine::new(
            LogLevel::Info,
            "engine",
            format!("line {i}"),
        )));
    }
    cx.run_until_parked();
    app.read_with(cx, |a, cx| {
        let lines = a.debug_panel().read(cx).log_lines();
        assert_eq!(lines.len(), 500);
        assert_eq!(lines.front().unwrap().message, "line 120");
        assert_eq!(lines.back().unwrap().message, "line 619");
    });
}

fn busy_in(conversation: &str) -> impl FnOnce(&mut HostSnapshot) {
    let conversation = conversation.to_string();
    move |s| {
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(evy_host::api::ActiveTurn {
            conversation_id: conversation,
            runtime: RuntimeKind::Pi,
            user_text: String::new(),
            started_at_ms: 0,
            cancelling: false,
            scheduled: false,
        });
    }
}

fn has(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, _| window.try_find(id).is_some())
}

#[gpui::test]
fn leaving_a_new_chat_mid_reply_offers_a_way_back_to_it_and_its_stop_button(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("plan my week");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t-new1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in("new1"));
    cx.run_until_parked();
    assert!(has(cx, "stop"));
    assert!(!has(cx, "show-reply"));

    // A new chat while the first reply streams: the reply's chat is not stored yet, so the
    // sidebar has no row for it. The composer offers the way back instead of Stop.
    click(cx, "new-chat");
    assert_eq!(open_conversation(&app, cx), None);
    assert!(!has(cx, "stop"));
    assert!(has(cx, "show-reply"));
    assert!(app.read_with(cx, |a, cx| a.sidebar().read(cx).conversations().is_empty()));

    // It keeps streaming meanwhile; a switch now waits for it to finish.
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "gym".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Drain,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert!(has(cx, "show-reply"));

    click(cx, "show-reply");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: plan my week", "streaming: Monday: gym"]
    );
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), "plan my week");
    assert!(!has(cx, "show-reply"));
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    // Once the reply has stopped there is nothing to go back to.
    fx.send(Event::TurnFailed {
        conversation_id: "new1".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(!has(cx, "show-reply"));
}

#[gpui::test]
fn a_second_send_waits_for_the_first_reply_and_keeps_its_draft(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "hi",
        "hello",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");

    // Two prompts before the engine says anything (the snapshot still reads Ready).
    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "first".into()
        }]
    );
    assert_eq!(composer_text(&app, cx), "second");
    click(cx, "send");
    assert!(fx.commands().is_empty());

    // The first reply streams untouched.
    fx.start_user_turn("c1", "t2", "first", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c1".into(),
        kind: ChunkKind::Message,
        text: "One".into(),
    });
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: hi", "evy[Pi]: hello", "me: first", "streaming: One"]
    );

    // It finishes: the kept draft sends.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "first",
        "One.",
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "c1".into(),
        turn_id: "t2".into(),
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "second".into()
        }]
    );

    // Refused before it started: I can send again.
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "EVY is getting ready. Try again in a moment.".into(),
        cancelled: false,
    });
    cx.run_until_parked();
    cx.simulate_input("third");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);

    // The engine goes away before answering: the composer stops waiting for a reply and says why
    // it stays off.
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is still replying. You can send once it's done.")
    );
    let (closed, _) = mpsc::unbounded_channel();
    drop(std::mem::replace(&mut fx.events, closed));
    cx.run_until_parked();
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY closed. Open EVY again to send.")
    );
}

#[gpui::test]
fn a_stopped_partial_reply_no_longer_shows_it_is_replying(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("long one");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c2", "t-c2", "long one", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c2".into(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    cx.run_until_parked();
    let replying = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        rows(app, cx)
            .iter()
            .find_map(|r| match r {
                Row::Streaming { replying, .. } => Some(*replying),
                _ => None,
            })
            .expect("a streaming row")
    };
    assert!(replying(&app, cx));
    fx.send(Event::TurnFailed {
        conversation_id: "c2".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    assert!(!replying(&app, cx));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: long one",
            "streaming: Part",
            "notice: I stopped this reply."
        ]
    );
}

fn highlighted(cx: &mut VisualTestContext, id: &str) -> Option<bool> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, _| window.find(id).selected())
}

#[gpui::test]
fn a_rollback_highlights_the_runtime_evy_is_going_back_to(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let status = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
    };
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };

    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Starting;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Start,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert_eq!(status(&app, cx).as_ref(), "Switching to Hermes…");
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is switching to Hermes. You can send once it's done.")
    );
    assert_eq!(highlighted(cx, "runtime-pi"), Some(false));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(true));

    fx.set_snapshot(|s| {
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::RollBack,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert_eq!(
        status(&app, cx).as_ref(),
        "Couldn't switch to Hermes. Going back to Pi…"
    );
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is going back to Pi. You can send once it's done.")
    );
    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));
}

#[gpui::test]
fn the_sending_flag_clears_however_a_send_ends(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "building image…".into(),
    };
    let (app, cx, mut fx) = open_app(cx, preparing);
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };

    // Not ready: the draft stays, and becoming ready does not think a send is in flight.
    cx.simulate_input("draft");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert_eq!(composer_text(&app, cx), "draft");
    fx.set_snapshot(|s| s.runtime.state = RuntimeState::Ready);
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "draft".into()
        }]
    );

    // Refused before the reply starts.
    fx.send(Event::TurnFailed {
        conversation_id: "c-refused".into(),
        error: "EVY is getting ready. Try again in a moment.".into(),
        cancelled: false,
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);

    // Cancel after the reply has started.
    fx.start_user_turn("c-cancel", "t-cancel-2", "second", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c-cancel".into(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    fx.set_snapshot(busy_in("c-cancel"));
    cx.run_until_parked();
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);
    fx.send(Event::TurnFailed {
        conversation_id: "c-cancel".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    cx.simulate_input("third");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);

    // The engine goes away mid-reply, on the chat that is open.
    fx.start_user_turn("c-cancel", "t-cancel-3", "third", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c-cancel".into(),
        kind: ChunkKind::Message,
        text: "Half".into(),
    });
    fx.set_snapshot(busy_in("c-cancel"));
    cx.run_until_parked();
    let (closed, _) = mpsc::unbounded_channel();
    drop(std::mem::replace(&mut fx.events, closed));
    cx.run_until_parked();
    let replying = rows(&app, cx).iter().any(|r| match r {
        Row::Streaming { replying, .. } => *replying,
        _ => false,
    });
    assert!(!replying, "a closed engine is not still replying");
    assert!(
        summary(&rows(&app, cx))
            .iter()
            .any(|r| r.contains("EVY closed"))
    );
    // The last snapshot still says `Busy`: the closure wins, and sending stays off.
    assert_eq!(
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
            .as_ref(),
        "EVY closed"
    );
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY closed. Open EVY again to send.")
    );
    cx.simulate_input("fourth");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
}

#[gpui::test]
fn show_reply_after_the_hidden_reply_finishes_or_fails(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("plan my week");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in("new1"));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));

    add_conversation(&fx.store, me(), "new1", "plan my week", 1_000);
    add_turn(
        &fx.store,
        me(),
        "new1",
        "t1",
        "plan my week",
        "Monday: gym",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "new1".into(),
        turn_id: "t1".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(!has(cx, "show-reply"));
    click(cx, "conversation-new1");
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: plan my week", "evy[Pi]: Monday: gym"]
    );

    // A later reply fails while this chat is not on screen.
    click(cx, "new-chat");
    cx.simulate_input("and Thursday");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new2", "t-new2", "and Thursday", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new2".into(),
        kind: ChunkKind::Message,
        text: "Thursday: ".into(),
    });
    fx.set_snapshot(busy_in("new2"));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));
    fx.send(Event::TurnFailed {
        conversation_id: "new2".into(),
        error: "the model stopped.".into(),
        cancelled: false,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(
        !has(cx, "show-reply"),
        "a finished or failed reply has no Stop button to return to"
    );
    assert!(
        !summary(&rows(&app, cx))
            .iter()
            .any(|r| r.contains("Thursday") || r.contains("model stopped")),
        "the failure stays off the chat that is open"
    );
}

fn double_click_at(cx: &mut VisualTestContext, id: &str, offset: gpui::Point<gpui::Pixels>) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.click_with_options(
            id,
            ClickOptions::new().with_count(2).with_offset(offset),
            cx,
        );
    });
}

fn element_width(cx: &mut VisualTestContext, id: &str) -> f32 {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).bounds().size.width.as_f32()
    })
}

fn drag_divider(cx: &mut VisualTestContext, id: &'static str, to_x: f32) {
    cx.update(|window, cx| {
        window.render_frame(cx);
        let from = window.find(id).bounds().center();
        window.drag(from, point(px(to_x), from.y), cx);
    });
}

#[gpui::test]
fn double_click_including_new_chat_title_requests_fit_but_controls_do_not(cx: &mut TestAppContext) {
    let fit = Rc::new(Cell::new(0));
    let (app, cx, fx) = open_app_with_fit_probe(cx, ready_snapshot(), Some(fit.clone()));
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();

    cx.update(|window, cx| window.double_click("new-chat", cx));
    cx.update(|window, cx| window.double_click("sidebar-host", cx));
    cx.update(|window, cx| window.double_click("runtime-hermes", cx));
    cx.update(|window, cx| window.double_click("empty-title", cx));
    cx.update(|window, cx| window.double_click("composer", cx));
    assert_eq!(fit.get(), 0);

    double_click_at(
        cx,
        "sidebar-titlebar",
        at(&FX.double_click.sidebar_titlebar),
    );
    assert_eq!(fit.get(), 1);
    double_click_at(cx, "chat-header", at(&FX.double_click.chat_header_left));
    double_click_at(cx, "chat-header", at(&FX.double_click.chat_header_right));
    assert_eq!(fit.get(), 3);
    let height = cx.update(|window, cx| {
        window.render_frame(cx);
        window.find("sidebar").bounds().size.height
    });
    double_click_at(
        cx,
        "sidebar",
        point(
            px(FX.double_click.sidebar_blank.x),
            height - px(FX.double_click.sidebar_blank.bottom_inset),
        ),
    );
    assert_eq!(fit.get(), 4);

    cx.update(|window, _| assert!(!window.is_fullscreen()));
    cx.update(|window, cx| window.double_click("conversation-c1", cx));
    cx.run_until_parked();
    assert_eq!(fit.get(), 4);
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .sidebar()
            .read(cx)
            .selected()
            .map(str::to_string)),
        Some("c1".into())
    );
}

fn layout() -> &'static LayoutSettings {
    &desktop().layout
}

#[gpui::test]
fn dragging_the_sidebar_divider_uses_the_spare_width(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    let start = element_width(cx, "sidebar");
    assert!((start - layout().sidebar.width).abs() < 1.);

    drag_divider(cx, "sidebar-divider", start + 140.);
    let wider = element_width(cx, "sidebar");
    assert!(
        wider > start + 100.,
        "dragging right widens the sidebar, got {start} -> {wider}"
    );

    drag_divider(cx, "sidebar-divider", 4_000.);
    let capped = element_width(cx, "sidebar");
    let viewport = cx.update(|window, _| window.viewport_size().width.as_f32());
    let max = viewport - layout().divider_width - layout().min_chat_width;
    assert!(
        (capped - max).abs() < 1.5,
        "sidebar stops where the chat stays usable ({capped} vs {max})"
    );

    drag_divider(cx, "sidebar-divider", -2_000.);
    let narrow = element_width(cx, "sidebar");
    assert!(
        (narrow - layout().sidebar.min_width).abs() < 1.5,
        "sidebar keeps a readable width, got {narrow}"
    );
}

#[gpui::test]
fn sidebar_width_comes_back_after_the_debug_panel_closes(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    drag_divider(cx, "sidebar-divider", 4_000.);
    let wide = element_width(cx, "sidebar");
    cx.simulate_keystrokes("cmd-d");
    let narrowed = element_width(cx, "sidebar");
    assert!(
        narrowed < wide - 100.,
        "the debug panel borrows width, {wide} -> {narrowed}"
    );
    cx.simulate_keystrokes("cmd-d");
    let restored = element_width(cx, "sidebar");
    assert!(
        (restored - wide).abs() < 1.5,
        "the chosen width returns, {wide} vs {restored}"
    );
}

#[gpui::test]
fn dragging_the_debug_divider_resizes_the_panel_beside_an_unchanged_sidebar(
    cx: &mut TestAppContext,
) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes("cmd-d");
    let viewport = cx.update(|window, _| window.viewport_size().width.as_f32());
    let start = element_width(cx, "debug-panel");
    assert!((start - layout().debug_panel.width).abs() < 1.);

    drag_divider(cx, "debug-divider", viewport - start - 100.);
    let wider = element_width(cx, "debug-panel");
    assert!(
        (wider - start - 100.).abs() < 5.,
        "dragging left widens the panel, got {start} -> {wider}"
    );

    drag_divider(cx, "debug-divider", -2_000.);
    let capped = element_width(cx, "debug-panel");
    let max =
        viewport - layout().sidebar.width - 2. * layout().divider_width - layout().min_chat_width;
    assert!(
        (capped - max).abs() < 1.5,
        "the panel stops where the chat stays usable ({capped} vs {max})"
    );
    assert!((element_width(cx, "sidebar") - layout().sidebar.width).abs() < 1.);

    drag_divider(cx, "debug-divider", 4_000.);
    let narrow = element_width(cx, "debug-panel");
    assert!(
        (narrow - layout().debug_panel.min_width).abs() < 1.5,
        "the panel keeps a readable width, got {narrow}"
    );
}

#[gpui::test]
fn dragging_across_my_message_selects_its_text(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "When does the ferry leave?",
        "At 07:30.",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");

    let selected = cx.update(|window, cx| {
        window.render_frame(cx);
        let bubble = window.find("transcript-0").bounds();
        let y = bubble.center().y;
        window.drag(point(bubble.left(), y), point(bubble.right(), y), cx);
        window.render_frame(cx);
        TextSelection::selected_text(window, cx)
    });
    assert_eq!(selected, "When does the ferry leave?");
}

#[gpui::test]
fn double_click_on_blank_transcript_requests_fit(cx: &mut TestAppContext) {
    let fit = Rc::new(Cell::new(0));
    let (_app, cx, fx) = open_app_with_fit_probe(cx, ready_snapshot(), Some(fit.clone()));
    double_click_at(cx, "chat-canvas", at(&FX.double_click.chat_canvas_empty));
    assert_eq!(fit.get(), 1);

    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "hi",
        "hello from the model",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");

    double_click_at(
        cx,
        "chat-canvas",
        at(&FX.double_click.chat_canvas_with_reply),
    );
    assert_eq!(fit.get(), 2);
    cx.update(|window, cx| window.double_click("transcript-1", cx));
    assert_eq!(
        fit.get(),
        2,
        "double-clicking the reply preserves the frame"
    );
}

// ---- installed settings ---------------------------------------------------------------------------

/// The quads painted exactly over an element, in scaled pixels.
fn quads_over(cx: &mut VisualTestContext, id: &str) -> Vec<gpui::Quad> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        let bounds = window.find(id).bounds().scale(window.scale_factor());
        let near = |a: gpui::ScaledPixels, b: gpui::ScaledPixels| (a.0 - b.0).abs() < 1.;
        window
            .painted_quads()
            .into_iter()
            .filter(|q| {
                near(q.bounds.origin.x, bounds.origin.x)
                    && near(q.bounds.origin.y, bounds.origin.y)
                    && near(q.bounds.size.width, bounds.size.width)
                    && near(q.bounds.size.height, bounds.size.height)
            })
            .collect()
    })
}

fn element_bounds(cx: &mut VisualTestContext, id: &str) -> gpui::Bounds<gpui::Pixels> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).bounds()
    })
}

fn scale(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| window.scale_factor())
}

/// What one window shows of the theme's shared values.
#[derive(Debug, PartialEq)]
struct Painted {
    /// Corner radius of the "New chat" row (sidebar) and the debug toggle (chat header).
    medium_radii: [f32; 2],
    /// Border width of "New chat", the composer, the debug panel header and the divider line.
    borders: [f32; 4],
    /// The "New chat" row's side margin and the space above the composer.
    md_steps: [f32; 2],
    /// Line boxes of small text: the sidebar host name and the composer hint.
    small_text: [f32; 2],
}

fn painted(cx: &mut VisualTestContext) -> Painted {
    let scale = scale(cx);
    let radius = |cx: &mut VisualTestContext, id: &str| {
        let quads = quads_over(cx, id);
        let q = quads
            .iter()
            .find(|q| q.corner_radii.top_left.0 > 0.)
            .unwrap_or_else(|| panic!("{id} paints no rounded quad: {quads:?}"));
        q.corner_radii.top_left.0 / scale
    };
    let border = |cx: &mut VisualTestContext, id: &str, edge: fn(&gpui::Quad) -> f32| {
        let quads = quads_over(cx, id);
        let width = quads.iter().map(edge).fold(0., f32::max);
        assert!(width > 0., "{id} paints no border: {quads:?}");
        width / scale
    };
    // The divider's visible line: the thin quad painted inside the drag target.
    let divider = element_bounds(cx, "sidebar-divider").scale(scale);
    let line = cx.update(|window, _| {
        window
            .painted_quads()
            .into_iter()
            .filter(|q| {
                q.bounds.origin.x.0 >= divider.origin.x.0
                    && q.bounds.origin.x.0 + q.bounds.size.width.0
                        <= divider.origin.x.0 + divider.size.width.0
                    && q.bounds.size.width.0 < divider.size.width.0
            })
            .map(|q| q.bounds.size.width.0)
            .fold(0., f32::max)
    }) / scale;
    let sidebar = element_bounds(cx, "sidebar");
    let new_chat = element_bounds(cx, "new-chat");
    let pad = element_bounds(cx, "composer-pad");
    let composer = element_bounds(cx, "composer");
    Painted {
        medium_radii: [radius(cx, "new-chat"), radius(cx, "toggle-debug")],
        borders: [
            border(cx, "new-chat", |q| q.border_widths.left.0),
            border(cx, "composer", |q| q.border_widths.top.0),
            // A one-sided border paints as a fill clipped to the border's strip.
            border(cx, "debug-titlebar", |q| {
                q.content_mask.bounds.size.height.0
            }),
            line,
        ],
        md_steps: [
            (new_chat.left() - sidebar.left()).as_f32(),
            (composer.top() - pad.top()).as_f32(),
        ],
        small_text: [
            element_bounds(cx, "sidebar-host").size.height.as_f32(),
            element_bounds(cx, "composer-hint").size.height.as_f32(),
        ],
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

/// One radius, one spacing step, one text size and the border width, changed once in the theme,
/// restyle the sidebar, the chat and the debug panel alike.
#[gpui::test]
fn a_theme_override_restyles_every_view(
    packaged: &mut TestAppContext,
    custom: &mut TestAppContext,
) {
    let settings = settings_with(|doc| merge(&mut doc["theme"], &FX.theme_override));
    let (_, packaged_cx, _fx) = open_app(packaged, ready_snapshot());
    packaged_cx.simulate_keystrokes("cmd-d");
    let before = painted(packaged_cx);
    let (_, custom_cx, _fx) = open_app_with(custom, ready_snapshot(), settings);
    custom_cx.simulate_keystrokes("cmd-d");
    let after = painted(custom_cx);

    for (painted, theme) in [(&before, &desktop().theme), (&after, &settings.theme)] {
        let rem = theme.text.normal.as_f32();
        let md = theme.spacing.md.0 * rem;
        assert!(
            painted
                .medium_radii
                .iter()
                .all(|r| close(*r, theme.radii.medium.as_f32())),
            "{painted:?}"
        );
        assert!(
            painted
                .borders
                .iter()
                .all(|b| close(*b, theme.border_width.as_f32())),
            "{painted:?}"
        );
        assert!(
            painted.md_steps.iter().all(|m| close(*m, md)),
            "{painted:?}"
        );
    }
    assert_ne!(desktop().theme.radii.medium, settings.theme.radii.medium);
    assert_ne!(desktop().theme.border_width, settings.theme.border_width);
    assert_ne!(desktop().theme.spacing.md, settings.theme.spacing.md);
    // Small text grows in proportion to its size wherever it is used.
    let ratio = settings.theme.text.small.as_f32() / desktop().theme.text.small.as_f32();
    for (b, a) in before.small_text.iter().zip(after.small_text) {
        assert!((a / b - ratio).abs() < 0.05, "{before:?} -> {after:?}");
    }
}

/// Remapped bindings drive both the shortcut and the hint the views print for it, including a
/// multi-key chord.
#[gpui::test]
fn remapped_bindings_trigger_their_actions_and_relabel_the_hints(cx: &mut TestAppContext) {
    let keys = &FX.remapped_keys;
    let settings = settings_with(|doc| {
        let bindings = doc["keybindings"].as_array_mut().unwrap();
        bindings.insert(
            0,
            serde_json::json!({ "keys": keys.new_chat, "action": "new_chat" }),
        );
        bindings.insert(
            0,
            serde_json::json!({ "keys": keys.toggle_debug_panel, "action": "toggle_debug_panel" }),
        );
    });
    let mut failed = ready_snapshot();
    failed.runtime.state = RuntimeState::Failed {
        error: "exited".into(),
    };
    let (app, cx, fx) = open_app_with(cx, failed, settings);

    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    let reason = reason.unwrap().to_string();
    assert!(reason.contains(&keys.debug_hint), "{reason}");

    cx.simulate_keystrokes(&keys.toggle_debug_panel);
    assert!(app.read_with(cx, |a, _| a.debug_open()));

    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_keystrokes(&keys.new_chat);
    assert_eq!(open_conversation(&app, cx), None);
}

// ---- history ordering (held replies) ------------------------------------------------------------

fn chat<R>(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&evy_desktop::chat_view::ChatView) -> R,
) -> R {
    app.read_with(cx, |a, cx| f(a.chat().read(cx)))
}

fn title(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    chat(app, cx, |c| c.title().to_string())
}

fn load_error(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<String> {
    chat(app, cx, |c| c.load_error().map(str::to_string))
}

fn has_pending(app: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    chat(app, cx, |c| c.has_pending())
}

fn open(id: &str) -> Asked {
    Asked::Open(id.into())
}

/// Two saved chats, `a` ("Alpha") and `b` ("Beta"), one turn each, listed in the sidebar.
fn seed_two_chats(fx: &Harness, cx: &mut VisualTestContext) {
    add_conversation(&fx.store, me(), "a", "Alpha", 1_000);
    add_turn(
        &fx.store,
        me(),
        "a",
        "ta",
        "qa",
        "ra",
        RuntimeKind::Pi,
        2_000,
    );
    add_conversation(&fx.store, me(), "b", "Beta", 3_000);
    add_turn(
        &fx.store,
        me(),
        "b",
        "tb",
        "qb",
        "rb",
        RuntimeKind::Pi,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
}

/// Hold A's read, open B, then answer A (`fail`: with an error): B shows none of it.
fn a_stale_reply_for_a_never_reaches_b(cx: &mut TestAppContext, fail: bool) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    click(cx, "conversation-a");
    assert_eq!(fx.history.held(), vec![open("a")]);
    click(cx, "conversation-b");
    // B waits for A's read to end (one in flight); nothing of A is on screen meanwhile.
    assert_eq!(fx.history.held(), vec![open("a")]);
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    assert!(rows(&app, cx).is_empty());

    if fail {
        fx.history.fail("Couldn't read Alpha.");
    } else {
        fx.history.release();
    }
    cx.run_until_parked();
    assert!(rows(&app, cx).is_empty(), "A's turns never reach B");
    assert_ne!(title(&app, cx), "Alpha");
    assert_eq!(load_error(&app, cx), None, "A's error never reaches B");
    // B is read next.
    assert_eq!(fx.history.held(), vec![open("b")]);

    fx.history.release();
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert_eq!(title(&app, cx), "Beta");
    assert_eq!(load_error(&app, cx), None);
    assert_eq!(fx.history.take_asked(), vec![open("a"), open("b")]);
    assert!(fx.history.held().is_empty());
}

#[gpui::test]
fn a_stale_successful_read_of_a_never_reaches_b(cx: &mut TestAppContext) {
    a_stale_reply_for_a_never_reaches_b(cx, false);
}

#[gpui::test]
fn a_stale_failed_read_of_a_never_reaches_b(cx: &mut TestAppContext) {
    a_stale_reply_for_a_never_reaches_b(cx, true);
}

#[gpui::test]
fn a_to_b_to_a_applies_only_the_latest_read_of_a(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    // A, B, back to A while the first read of A is out.
    click(cx, "conversation-a");
    click(cx, "conversation-b");
    click(cx, "conversation-a");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("a"));
    assert_eq!(fx.history.held(), vec![open("a")]);

    // The first A answers (with what was saved then): it belongs to an earlier visit, so it is
    // dropped even though it is the same chat.
    fx.history.release();
    cx.run_until_parked();
    assert!(rows(&app, cx).is_empty());
    assert_ne!(title(&app, cx), "Alpha");

    // Only the latest visit's read applies, with what is saved by then. B was never read.
    add_turn(
        &fx.store,
        me(),
        "a",
        "ta2",
        "qa2",
        "ra2",
        RuntimeKind::Pi,
        5_000,
    );
    assert_eq!(fx.history.held(), vec![open("a")]);
    fx.history.release();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: qa", "evy[Pi]: ra", "me: qa2", "evy[Pi]: ra2"]
    );
    assert_eq!(title(&app, cx), "Alpha");
    assert_eq!(fx.history.take_asked(), vec![open("a"), open("a")]);

    // Again, with the first A failing: its error is not the latest visit's.
    click(cx, "conversation-b");
    fx.history.release();
    cx.run_until_parked();
    click(cx, "conversation-a");
    click(cx, "conversation-b");
    click(cx, "conversation-a");
    fx.history.fail("Couldn't read Alpha.");
    cx.run_until_parked();
    assert_eq!(load_error(&app, cx), None);
    assert!(rows(&app, cx).is_empty());
    fx.history.release();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: qa", "evy[Pi]: ra", "me: qa2", "evy[Pi]: ra2"]
    );
    assert_eq!(load_error(&app, cx), None);
    assert_eq!(
        fx.history.take_asked(),
        vec![open("b"), open("a"), open("a")]
    );
    assert!(fx.history.held().is_empty());
}

#[gpui::test]
fn a_reply_after_new_chat_changes_nothing_and_asks_nothing_more(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    click(cx, "conversation-a");
    // A change while A's read is out queues one more read of A.
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(fx.history.held(), vec![open("a"), Asked::List]);

    // New chat drops the queued read; the one out answers into nothing.
    click(cx, "new-chat");
    fx.history.release_first(&open("a"));
    fx.history.release_first(&Asked::List);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx), None);
    assert!(rows(&app, cx).is_empty());
    assert_eq!(title(&app, cx), "New chat");
    assert_eq!(load_error(&app, cx), None);
    app.read_with(cx, |a, cx| {
        assert_eq!(a.sidebar().read(cx).selected(), None)
    });
    assert!(fx.history.held().is_empty(), "no read follows New chat");
    assert_eq!(fx.history.take_asked(), vec![open("a"), Asked::List]);
}

/// `c1` ("Ferry plans", one turn of mine: "hi" / "hello"), open, with nothing held.
fn open_ferry_plans(fx: &Harness, cx: &mut VisualTestContext) {
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "hi",
        "hello",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
}

fn message(conversation_id: &str, text: &str) -> Event {
    Event::Chunk {
        conversation_id: conversation_id.into(),
        kind: ChunkKind::Message,
        text: text.into(),
    }
}

fn finished(conversation_id: &str, turn_id: &str) -> Event {
    Event::TurnFinished {
        conversation_id: conversation_id.into(),
        turn_id: turn_id.into(),
    }
}

#[gpui::test]
fn a_held_read_turns_a_burst_of_changes_into_one_follow_up(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("what next?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t3", "what next?", RuntimeKind::Pi);
    cx.run_until_parked();
    fx.history.hold();
    fx.history.take_asked();

    // Sync keeps saying the store changed while the reply streams; a peer turn lands midway.
    let mut streamed = String::new();
    for i in 0..24 {
        let chunk = format!("w{i:02} ");
        streamed.push_str(&chunk);
        fx.send(message("c1", &chunk));
        fx.send(Event::StoreChanged);
        if i == 12 {
            add_turn(
                &fx.store,
                peer(),
                "c1",
                "t2",
                "from b",
                "answered on B",
                RuntimeKind::Hermes,
                3_000,
            );
        }
    }
    cx.run_until_parked();
    // One read per view, however many changes and chunks.
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("c1")]);
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: hi".to_string(),
            "evy[Pi]: hello".to_string(),
            "me: what next?".to_string(),
            format!("streaming: {streamed}"),
        ]
    );

    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    let with_peer = |streamed: &str| {
        vec![
            "me: hi".to_string(),
            "evy[Pi]: hello".to_string(),
            "me: from b".to_string(),
            "evy[Hermes from B]: answered on B".to_string(),
            "me: what next?".to_string(),
            format!("streaming: {streamed}"),
        ]
    };
    assert_eq!(summary(&rows(&app, cx)), with_peer(&streamed));
    // Exactly one follow-up for the whole burst.
    assert_eq!(fx.history.take_asked(), vec![open("c1")]);

    // It reads what is saved when it is answered.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2b",
        "later from b",
        "later on B",
        RuntimeKind::Hermes,
        3_500,
    );
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    let mut latest = with_peer(&streamed);
    latest.splice(
        4..4,
        [
            "me: later from b".to_string(),
            "evy[Hermes from B]: later on B".to_string(),
        ],
    );
    assert_eq!(summary(&rows(&app, cx)), latest);
    assert!(fx.history.take_asked().is_empty(), "no read after that");

    // The sidebar coalesced the same way: one list, then one follow-up list.
    fx.history.release_first(&Asked::List);
    cx.run_until_parked();
    assert_eq!(fx.history.take_asked(), vec![Asked::List]);
    fx.history.release_first(&Asked::List);
    cx.run_until_parked();
    assert!(fx.history.take_asked().is_empty());
    assert!(fx.history.held().is_empty());
}

#[gpui::test]
fn a_peer_turn_and_then_my_commit_each_replace_nothing_twice(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("what next?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t3", "what next?", RuntimeKind::Pi);
    fx.send(message("c1", "Let me"));
    cx.run_until_parked();
    fx.history.hold();

    // A peer's turn is saved mid-stream; more text streams while its read is out.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.send(Event::StoreChanged);
    fx.send(message("c1", " check"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: what next?",
            "streaming: Let me check"
        ]
    );
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    let streaming = [
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "streaming: Let me check",
    ];
    assert_eq!(
        summary(&rows(&app, cx)),
        streaming,
        "once, above the stream"
    );

    // The same refresh again (sync moved a cursor twice): nothing moves.
    fx.send(Event::StoreChanged);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), streaming);
    assert!(chat(&app, cx, |c| c.is_replying()));

    // My turn commits and its StoreChanged comes before TurnFinished.
    fx.history.hold();
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t3",
        "what next?",
        "Let me check.",
        RuntimeKind::Pi,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    // Until the read answers, the stream stands in for it.
    assert_eq!(summary(&rows(&app, cx)), streaming);
    fx.history.resume();
    cx.run_until_parked();
    let done = [
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "evy[Pi]: Let me check.",
    ];
    assert_eq!(
        summary(&rows(&app, cx)),
        done,
        "the stream is replaced once"
    );
    assert!(!chat(&app, cx, |c| c.is_replying()));

    // The finish changes nothing more.
    fx.history.take_asked();
    fx.send(finished("c1", "t3"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), done);
    assert!(!has_pending(&app, cx));
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("c1")]);
}

#[gpui::test]
fn a_finish_before_a_stale_read_keeps_the_pair_until_a_fresh_read(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("two?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.history.hold();
    fx.history.take_asked();

    // The read asked for at the start is still out when the turn finishes.
    fx.start_user_turn("c1", "t2", "two?", RuntimeKind::Pi);
    fx.send(message("c1", "Answer two"));
    fx.send(finished("c1", "t2"));
    cx.run_until_parked();
    assert_eq!(fx.history.held(), vec![open("c1"), Asked::List]);
    let pending = [
        "me: hi",
        "evy[Pi]: hello",
        "me: two?",
        "evy[Pi]: Answer two",
    ];
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));

    // That read answers from before the commit: the pair stays (no blank, no duplicate).
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));
    // The read asked for at the finish follows.
    assert_eq!(fx.history.held(), vec![Asked::List, open("c1")]);

    // Another turn starts before that read answers: it streams below the pending pair.
    cx.simulate_input("three?");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);
    fx.start_user_turn("c1", "t3", "three?", RuntimeKind::Pi);
    fx.send(message("c1", "Answer"));
    fx.send(message("c1", " three"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: two?",
            "evy[Pi]: Answer two",
            "me: three?",
            "streaming: Answer three"
        ]
    );

    // The fresh read sees the commit: the saved copy replaces the pair, the stream stays.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "two?",
        "Answer two.",
        RuntimeKind::Pi,
        3_000,
    );
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    let fresh = [
        "me: hi",
        "evy[Pi]: hello",
        "me: two?",
        "evy[Pi]: Answer two.",
        "me: three?",
        "streaming: Answer three",
    ];
    assert_eq!(summary(&rows(&app, cx)), fresh);
    assert!(!has_pending(&app, cx));
    assert!(chat(&app, cx, |c| c.is_replying()));

    // The read the second start asked for changes nothing.
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), fresh);

    // Streaming continues after the rows above changed.
    fx.send(message("c1", "!"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)).last().map(String::as_str),
        Some("streaming: Answer three!")
    );
}

#[gpui::test]
fn a_scheduled_run_filtered_from_history_retires_its_pending_pair(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    // A schedule run here streams and finishes while the read from its start is out.
    fx.send(Event::TurnStarted {
        conversation_id: "c1".into(),
        turn_id: "ts-a".into(),
        user_text: "daily summary".into(),
        runtime: RuntimeKind::Pi,
        scheduled: true,
        title: "daily summary".into(),
    });
    fx.send(message("c1", "Summary from A"));
    fx.send(finished("c1", "ts-a"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    let pending = [
        "me: hi",
        "evy[Pi]: hello",
        "me: daily summary",
        "evy[Pi]: Summary from A",
    ];
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));
    assert!(
        rows(&app, cx).iter().any(|r| matches!(
            r,
            Row::Mine {
                scheduled: true,
                ..
            }
        )),
        "shown as the scheduled prompt it is"
    );

    // The read from before the finish cannot retire it just because its turn is missing.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));

    // The peer's run of the same occurrence won; history shows that one only.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "ts-b",
        "daily summary",
        "Summary from B",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert!(!has_pending(&app, cx));
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: daily summary",
            "evy[Hermes from B]: Summary from B"
        ],
        "my losing run is not made up into history"
    );
}

#[gpui::test]
fn a_failed_refresh_keeps_the_rows_and_the_next_read_clears_the_error(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.release_first(&Asked::List);
    fx.history
        .fail_first(&open("c1"), "Couldn't read this chat.");
    cx.run_until_parked();
    let before = ["me: hi", "evy[Pi]: hello"];
    assert_eq!(summary(&rows(&app, cx)), before, "the rows I had stay");
    assert_eq!(title(&app, cx), "Ferry plans");
    assert_eq!(
        load_error(&app, cx).as_deref(),
        Some("Couldn't read this chat.")
    );
    assert!(fx.history.held().is_empty(), "no automatic retry");

    // The next change reads again and recovers.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "q2",
        "a2",
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: hi", "evy[Pi]: hello", "me: q2", "evy[Pi]: a2"]
    );
    assert_eq!(load_error(&app, cx), None);
}

#[gpui::test]
fn a_failed_or_cancelled_partial_outlives_refreshes_and_late_replies(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();

    // A reply I stop; the read its start asked for is still out.
    cx.simulate_input("long one");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t2", "long one", RuntimeKind::Pi);
    fx.send(message("c1", "Part"));
    fx.set_snapshot(busy_in("c1"));
    cx.run_until_parked();
    assert!(has(cx, "stop"));
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    let stopped = [
        "me: hi",
        "evy[Pi]: hello",
        "me: long one",
        "streaming: Part",
        "notice: I stopped this reply.",
    ];
    assert_eq!(summary(&rows(&app, cx)), stopped);
    assert!(!has(cx, "stop"));

    // The late read, a failed refresh and a good one: the partial stays, Stop does not return.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), stopped);
    assert!(!has(cx, "stop"));
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history
        .fail_first(&open("c1"), "Couldn't read this chat.");
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), stopped);
    assert!(load_error(&app, cx).is_some());
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), stopped);
    assert_eq!(load_error(&app, cx), None);
    assert!(!has(cx, "stop"));
    assert!(!chat(&app, cx, |c| c.is_replying()));

    // A reply that fails: the same, with the reason.
    cx.simulate_input("retry");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);
    fx.start_user_turn("c1", "t3", "retry", RuntimeKind::Pi);
    fx.send(message("c1", "Half"));
    fx.set_snapshot(busy_in("c1"));
    cx.run_until_parked();
    assert!(has(cx, "stop"));
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "the model stopped.".into(),
        cancelled: false,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    let failed = [
        "me: hi",
        "evy[Pi]: hello",
        "me: retry",
        "streaming: Half",
        "notice: EVY couldn't finish this reply: the model stopped.",
    ];
    assert_eq!(summary(&rows(&app, cx)), failed);
    fx.send(Event::StoreChanged);
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), failed);
    assert!(!has(cx, "stop"));
}

#[gpui::test]
fn leaving_a_reply_reads_only_the_chat_on_screen(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    click(cx, "conversation-a");
    cx.simulate_input("plan");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("a", "ta2", "plan", RuntimeKind::Pi);
    fx.send(message("a", "Monday"));
    fx.set_snapshot(busy_in("a"));
    cx.run_until_parked();
    assert!(has(cx, "stop"));
    fx.history.take_asked();

    // Away to B: B is read, A's reply keeps its buffer and is one click away.
    click(cx, "conversation-b");
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert!(!has(cx, "stop"));
    assert!(has(cx, "show-reply"));
    assert_eq!(fx.history.take_asked(), vec![open("b")]);

    // The hidden reply streams and uses a tool: nothing is read for it.
    fx.send(message("a", ": gym"));
    fx.send(Event::ToolActivity {
        conversation_id: "a".into(),
        activity: evy_host::api::ToolActivity {
            id: "tool-1".into(),
            title: Some("Calendar".into()),
            status: Some("completed".into()),
            input: None,
            output: None,
        },
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert!(fx.history.take_asked().is_empty());

    // Show reply: A with the whole stream, and its Stop button.
    click(cx, "show-reply");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("a"));
    app.read_with(cx, |a, cx| {
        assert_eq!(a.sidebar().read(cx).selected(), Some("a"))
    });
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: qa",
            "evy[Pi]: ra",
            "me: plan",
            "streaming: Monday: gym"
        ]
    );
    assert_eq!(fx.history.take_asked(), vec![open("a")]);
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    // Away again; A's reply finishes out of sight. Only the list and the chat on screen are read.
    click(cx, "conversation-b");
    fx.history.take_asked();
    add_turn(
        &fx.store,
        me(),
        "a",
        "ta2",
        "plan",
        "Monday: gym",
        RuntimeKind::Pi,
        5_000,
    );
    fx.send(finished("a", "ta2"));
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(!has(cx, "show-reply"));
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("b")]);

    // A schedule runs in A in the background: B stays open and A is not read.
    let scheduled = |turn_id: &str| Event::TurnStarted {
        conversation_id: "a".into(),
        turn_id: turn_id.into(),
        user_text: "daily summary".into(),
        runtime: RuntimeKind::Pi,
        scheduled: true,
        title: "daily summary".into(),
    };
    fx.send(scheduled("ts1"));
    fx.send(message("a", "Summary"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    app.read_with(cx, |a, cx| {
        assert_eq!(a.sidebar().read(cx).selected(), Some("b"))
    });
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert!(fx.history.take_asked().is_empty());
    fx.send(finished("a", "ts1"));
    cx.run_until_parked();
    assert!(!fx.history.take_asked().contains(&open("a")));

    // Not even when I am waiting for a new chat of my own to open.
    click(cx, "new-chat");
    cx.simulate_input("fresh");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);
    fx.history.take_asked();
    fx.send(scheduled("ts2"));
    fx.send(message("a", "Summary"));
    fx.send(finished("a", "ts2"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx), None, "a schedule never steals");
    assert!(rows(&app, cx).is_empty());
    assert!(!fx.history.take_asked().contains(&open("a")));
    // My own reply still opens its chat when it starts.
    fx.start_user_turn("new1", "t-new1", "fresh", RuntimeKind::Pi);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
}

#[gpui::test]
fn a_held_read_never_blocks_typing_tools_renames_or_quit(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t1",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    fx.history.hold();
    fx.history.take_asked();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(fx.history.held(), vec![Asked::List, open("c1")]);

    // Typing and sending while the read is out.
    cx.simulate_input("draft");
    assert_eq!(composer_text(&app, cx), "draft");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "draft".into()
        }]
    );
    assert_eq!(composer_text(&app, cx), "");

    // The reply starts and uses a tool; the peer is renamed.
    fx.start_user_turn("c1", "t2", "draft", RuntimeKind::Pi);
    fx.set_snapshot(busy_in("c1"));
    let tool = |status: &str| Event::ToolActivity {
        conversation_id: "c1".into(),
        activity: evy_host::api::ToolActivity {
            id: "tool-1".into(),
            title: Some("Search".into()),
            status: Some(status.into()),
            input: None,
            output: None,
        },
    };
    fx.send(tool("in_progress"));
    fx.send(tool("completed"));
    fx.set_snapshot(|s| s.peers[0].name = Some("Laptop".into()));
    cx.run_until_parked();
    let shown = rows(&app, cx);
    assert_eq!(
        summary(&shown),
        [
            "me: from b",
            "evy[Hermes from Laptop]: answered on B",
            "me: draft",
            "streaming: "
        ]
    );
    let tools = shown.iter().find_map(|r| match r {
        Row::Streaming { tools, .. } => Some(tools.clone()),
        _ => None,
    });
    assert_eq!(
        tools
            .unwrap()
            .iter()
            .map(|t| t.status.clone())
            .collect::<Vec<_>>(),
        [Some("completed".to_string())]
    );
    // None of that asked for anything.
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("c1")]);

    // Commands still work.
    click(cx, "toggle-debug");
    assert!(app.read_with(cx, |a, _| a.debug_open()));
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    // Quit while the read is still out.
    cx.simulate_keystrokes("cmd-q");
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    fx.done.take().unwrap().send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    assert!(cx.simulate_close());
    cx.run_until_parked();

    // The engine answers after teardown: nothing changes, nothing more is asked.
    let title_before = title(&app, cx);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "draft",
        "late",
        RuntimeKind::Pi,
        3_000,
    );
    fx.history.resume();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(rows(&app, cx), shown);
    assert_eq!(title(&app, cx), title_before);
    assert!(fx.history.take_asked().is_empty());
    assert!(fx.commands().is_empty());
}
