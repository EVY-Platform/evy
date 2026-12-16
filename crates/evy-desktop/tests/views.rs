//! `#[gpui::test]` view tests. The root view gets fabricated `EngineHandle` parts (channels, a
//! snapshot watch, a `done` oneshot); there is no engine. Saved chats come from a fake history
//! responder (`support/history.rs`) that the test seeds through a temp `Store` and can hold, fail
//! or release request by request.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use evy_desktop::FitScreen;
use evy_desktop::app_view::{AppView, ShutdownState};
use evy_desktop::chat_view::{ApprovalPrompt, Row, choice_id};
use evy_desktop::settings::{AppAction, DesktopSettings, LayoutSettings, desktop};
use evy_host::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView,
    AuditOutcome, AuditView, ChunkKind, ClassifierStatus, Command, Event, GrantView, HostSnapshot,
    LogLevel, LogLine, ModelState, OwnerDecision, PeerState, PeerStatus, RevokeOutcome,
    RuntimeState, SwitchStatus, SwitchStep,
};
use evy_host::config::{Os, PerOs};
use evy_host::engine::EngineHandle;
use evy_host::record::{ConversationBody, RecordBody, RecordKind, TurnBody, now_ms};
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
    /// Bindings placed before the packaged ones, one set per OS.
    remapped_keys: PerOs<RemappedKeys>,
    /// Permission questions, grants and history.
    approval: ApprovalFixture,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemappedKeys {
    new_chat: String,
    toggle_debug_panel: String,
    /// What the failed-runtime notice prints for `toggle_debug_panel`.
    debug_hint: String,
    /// A `new_chat` binding spelled with `secondary-`, which GPUI cannot install as written.
    secondary_new_chat: String,
    /// The keys `secondary_new_chat` means on this OS.
    secondary_new_chat_pressed: String,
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

    /// A schedule run started in `conversation_id` as `turn_id`.
    fn scheduled_start(&self, conversation_id: &str, turn_id: &str, text: &str) {
        self.send(Event::TurnStarted {
            conversation_id: conversation_id.into(),
            turn_id: turn_id.into(),
            user_text: text.into(),
            runtime: RuntimeKind::Pi,
            scheduled: true,
            title: text.into(),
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

/// The first binding of `action` in settings parsed for one OS.
fn binding(settings: &'static DesktopSettings, action: AppAction) -> &'static str {
    settings
        .keybindings
        .iter()
        .find(|b| b.action == action)
        .unwrap_or_else(|| panic!("{action:?} has no key binding"))
        .keys
        .as_str()
}

/// Every packaged binding of `action`, in declaration order.
fn packaged_bindings(action: AppAction) -> Vec<&'static str> {
    desktop()
        .keybindings
        .iter()
        .filter(|b| b.action == action)
        .map(|b| b.keys.as_str())
        .collect()
}

/// The packaged settings for `os` with `adjust` applied, validated and kept for the test's
/// lifetime. `adjust` sees the file, including the per-OS dictionaries, before they resolve.
fn settings_with(os: Os, adjust: impl FnOnce(&mut serde_json::Value)) -> &'static DesktopSettings {
    let mut doc: serde_json::Value =
        serde_json::from_str(evy_desktop::settings::DESKTOP_JSON).unwrap();
    adjust(&mut doc);
    let settings = DesktopSettings::parse_for(&doc.to_string(), os).unwrap();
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

#[allow(
    clippy::too_many_arguments,
    reason = "a test helper that spells out every column of a turn"
)]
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

fn chat<R>(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&evy_desktop::chat_view::ChatView) -> R,
) -> R {
    app.read_with(cx, |a, cx| f(a.chat().read(cx)))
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
    open_ferry_plans(&fx, cx);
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
    let quit = packaged_bindings(AppAction::Quit);
    cx.simulate_keystrokes(quit[0]);
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Closing…");

    // Closing the window is refused while the engine shuts down, and Shutdown is not resent.
    assert!(!cx.simulate_close());
    cx.simulate_keystrokes(quit[0]);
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
    cx.simulate_keystrokes(packaged_bindings(AppAction::Quit)[1]);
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
    fx.send(message("c9", "po"));
    cx.run_until_parked();
    // An earlier turn of the same chat finishes late: the stream is not that turn.
    fx.send(finished("c9", "t-earlier"));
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
    let toggle = binding(desktop(), AppAction::ToggleDebugPanel);
    cx.simulate_keystrokes(toggle);
    assert!(app.read_with(cx, |a, _| a.debug_open()));
    cx.simulate_keystrokes(toggle);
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
        step: "checking the Pi install…".into(),
    };
    let (app, cx, mut fx) = open_app(cx, preparing);
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };
    let r = reason(&app, cx).expect("disabled while preparing");
    assert!(r.contains("getting Pi ready"), "{r}");
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Preparing Pi: checking the Pi install…");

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
            error: "Pi did not start".into(),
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

/// When EVY's own second look at each step could not start, the status line says its rules
/// decide alone; while it starts or once it runs, nothing is added.
#[gpui::test]
fn the_status_line_says_when_evy_checks_steps_with_its_rules_alone(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let status = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
            .to_string()
    };
    let model = ready_snapshot().model.model;
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
    fx.set_snapshot(|s| s.classifier = ClassifierStatus::Unavailable("no library".into()));
    cx.run_until_parked();
    let text = status(&app, cx);
    assert_eq!(
        text,
        format!("Ready · {model} · EVY is checking each step with its rules alone")
    );
    assert!(!text.contains("library"), "{text}");
    fx.set_snapshot(|s| s.classifier = ClassifierStatus::Ready);
    cx.run_until_parked();
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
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
        step: "checking the Pi install…".into(),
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
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));

    click(cx, "restart-runtime");
    assert_eq!(fx.commands(), vec![Command::RestartRuntime]);

    click(cx, "copy-host-id");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(me())
    );

    // Add peer: a bad ID is refused with a reason; a good one is sent and the input clears.
    cx.update(|window, cx| {
        let delta = gpui::ScrollDelta::Pixels(point(px(FX.debug_scroll.x), px(FX.debug_scroll.y)));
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
    cx.simulate_keystrokes("secondary-a backspace");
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
    open_ferry_plans(&fx, cx);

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
        step: "checking the Pi install…".into(),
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
    let toggle = binding(desktop(), AppAction::ToggleDebugPanel);
    cx.simulate_keystrokes(toggle);
    let narrowed = element_width(cx, "sidebar");
    assert!(
        narrowed < wide - 100.,
        "the debug panel borrows width, {wide} -> {narrowed}"
    );
    cx.simulate_keystrokes(toggle);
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
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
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
    let settings = settings_with(Os::current().unwrap(), |doc| {
        merge(&mut doc["theme"], &FX.theme_override);
    });
    let (_, packaged_cx, _fx) = open_app(packaged, ready_snapshot());
    packaged_cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    let before = painted(packaged_cx);
    let (_, custom_cx, _fx) = open_app_with(custom, ready_snapshot(), settings);
    custom_cx.simulate_keystrokes(binding(settings, AppAction::ToggleDebugPanel));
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
/// multi-key chord. Each OS is parsed on its own and runs as that OS's application: the chords
/// are that OS's bindings, and a `secondary-` binding installs as that OS's modifier.
#[gpui::test]
fn remapped_bindings_trigger_their_actions_and_relabel_the_hints(
    macos: &mut TestAppContext,
    linux: &mut TestAppContext,
) {
    remapped_bindings(macos, Os::Macos);
    remapped_bindings(linux, Os::Linux);
}

fn remapped_bindings(cx: &mut TestAppContext, os: Os) {
    let platform = cx.read(gpui::App::platform_info);
    cx.set_platform_info(gpui::PlatformInfo {
        os: match os {
            Os::Macos => gpui::OperatingSystem::Mac,
            Os::Linux => gpui::OperatingSystem::Linux,
        },
        ..platform
    });
    let keys = FX.remapped_keys.get(os);
    let settings = settings_with(os, |doc| {
        let bindings = doc["keybindings"][os.as_str()].as_array_mut().unwrap();
        bindings.insert(
            0,
            serde_json::json!({ "keys": &keys.secondary_new_chat, "action": "new_chat" }),
        );
        bindings.insert(
            0,
            serde_json::json!({ "keys": &keys.new_chat, "action": "new_chat" }),
        );
        bindings.insert(
            0,
            serde_json::json!({
                "keys": &keys.toggle_debug_panel,
                "action": "toggle_debug_panel"
            }),
        );
    });
    let mut failed = ready_snapshot();
    failed.runtime.state = RuntimeState::Failed {
        error: "exited".into(),
    };
    let (app, cx, fx) = open_app_with(cx, failed, settings);

    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    let reason = reason.unwrap().to_string();
    assert!(reason.contains(&keys.debug_hint), "{os:?} {reason}");

    cx.simulate_keystrokes(&keys.toggle_debug_panel);
    assert!(app.read_with(cx, |a, _| a.debug_open()));

    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_keystrokes(&keys.new_chat);
    assert_eq!(open_conversation(&app, cx), None);

    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_keystrokes(&keys.secondary_new_chat_pressed);
    assert_eq!(open_conversation(&app, cx), None, "{os:?}");
}

// ---- permission questions -------------------------------------------------------------------------

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalFixture {
    timeout_ms: i64,
    conversation: String,
    other_conversation: String,
    prompt: String,
    question: String,
    explanation: String,
    category: String,
    remembers: String,
    effect: Vec<FactFixture>,
    details: String,
    choices: Vec<ChoiceFixture>,
    second_question: String,
    third_question: String,
    control: ControlFixture,
    long: LongFixture,
    /// Tab presses allowed to reach a question's button.
    focus_attempts: usize,
    grants: Vec<GrantFixture>,
    history: Vec<AuditFixture>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FactFixture {
    label: String,
    value: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoiceFixture {
    decision: OwnerDecision,
    label: String,
}

/// Text with control and invisible characters, and how the question shows it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlFixture {
    question: String,
    question_shown: String,
    value: String,
    value_shown: String,
    details: String,
    details_shown: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LongFixture {
    /// One line of a long diff, repeated `lines` times.
    line: String,
    lines: usize,
    /// How many times the message fact repeats its sentence.
    message_repeats: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantFixture {
    id: String,
    kind: ApprovalKind,
    category: String,
    account: Option<String>,
    scope: Option<String>,
    granted_at_ms: i64,
    expires_at_ms: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditFixture {
    ts_ms: i64,
    kind: Option<ApprovalKind>,
    category: String,
    outcome: AuditOutcome,
    summary: String,
    #[serde(default)]
    added_by_evy: bool,
}

fn ap() -> &'static ApprovalFixture {
    &FX.approval
}

fn key(name: &str) -> ApprovalKey {
    ApprovalKey(name.into())
}

/// The packaged question: send an email, medium risk, approve, remember or decline.
fn question(request: &str, conversation: &str) -> ApprovalView {
    let a = ap();
    ApprovalView {
        request: key(request),
        conversation_id: conversation.into(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: a.category.clone(),
        remembers: Some(a.remembers.clone()),
        question: a.question.clone(),
        explanation: a.explanation.clone(),
        effect: a
            .effect
            .iter()
            .map(|f| ApprovalFact {
                label: f.label.clone(),
                value: f.value.clone(),
            })
            .collect(),
        details: a.details.clone(),
        details_clipped: false,
        choices: a
            .choices
            .iter()
            .map(|c| ApprovalChoice {
                decision: c.decision,
                label: c.label.clone(),
            })
            .collect(),
        expires_at_ms: now_ms() + a.timeout_ms,
    }
}

fn grants() -> Vec<GrantView> {
    ap().grants
        .iter()
        .map(|g| GrantView {
            id: g.id.clone(),
            kind: g.kind,
            category: g.category.clone(),
            account: g.account.clone(),
            scope: g.scope.clone(),
            granted_at_ms: g.granted_at_ms,
            expires_at_ms: g.expires_at_ms,
        })
        .collect()
}

fn history() -> Vec<AuditView> {
    ap().history
        .iter()
        .map(|h| AuditView {
            ts_ms: h.ts_ms,
            kind: h.kind,
            category: h.category.clone(),
            outcome: h.outcome,
            summary: h.summary.clone(),
            added_by_evy: h.added_by_evy,
        })
        .collect()
}

fn prompt(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<ApprovalPrompt> {
    app.read_with(cx, |app, cx| app.chat().read(cx).approval_prompt())
}

/// Let the question on screen take clicks (it ignores them for the arm delay after it appears).
fn arm(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(desktop().chat.approval.arm_delay);
    cx.run_until_parked();
}

fn disabled(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).disabled() == Some(true)
    })
}

fn visible(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).visible()
    })
}

/// Scroll an element to its end.
fn scroll_down(cx: &mut VisualTestContext, id: &str) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        let delta = gpui::ScrollDelta::Pixels(point(gpui::Pixels::ZERO, px(FX.debug_scroll.y)));
        window.scroll(id, delta, cx);
    });
    cx.run_until_parked();
}

fn label(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).label().map(str::to_string)
    })
}

fn choice(request: &str, decision: OwnerDecision) -> String {
    choice_id(&key(request), decision)
}

fn resolve(request: &str, decision: OwnerDecision) -> Command {
    Command::ResolvePermission {
        request: key(request),
        decision,
    }
}

/// Open the stored trip chat, send the prompt and let its turn start: EVY is replying there.
fn replying_in_trip(app: &Entity<AppView>, cx: &mut VisualTestContext, fx: &mut Harness) {
    let a = ap();
    add_conversation(&fx.store, me(), &a.conversation, "Trip", 1_000);
    add_conversation(&fx.store, me(), &a.other_conversation, "Groceries", 500);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, &format!("conversation-{}", a.conversation));
    assert_eq!(
        open_conversation(app, cx).as_deref(),
        Some(a.conversation.as_str())
    );
    cx.simulate_input(&a.prompt);
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn(&a.conversation, "t-approval", &a.prompt, RuntimeKind::Pi);
    fx.set_snapshot(busy_in(&a.conversation));
    cx.run_until_parked();
}

fn ask(fx: &Harness, questions: Vec<ApprovalView>) {
    fx.set_snapshot(move |s| s.pending_approvals = questions);
}

#[gpui::test]
fn approval_after_turn_events_shows_the_exact_effect_above_the_composer(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();

    let shown = prompt(&app, cx).expect("the question is on screen");
    assert_eq!(shown.request, key("q1"));
    assert_eq!(shown.question, a.question);
    assert_eq!(shown.explanation, a.explanation);
    assert_eq!(
        shown.facts,
        a.effect
            .iter()
            .map(|f| (f.label.clone(), f.value.clone()))
            .collect::<Vec<_>>()
    );
    assert!(shown.covers.contains(&a.remembers), "{}", shown.covers);
    assert_eq!(shown.subject, format!("{} action", a.category));
    assert_eq!(
        shown.choices,
        a.choices
            .iter()
            .map(|c| (c.decision, c.label.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(shown.more, 0);
    assert!(!shown.scheduled && !shown.expired && shown.answered.is_none());
    assert!(shown.remaining.ends_with("left"), "{}", shown.remaining);
    // Details stay folded until I ask for them.
    assert!(!shown.details_open);
    assert!(!has(cx, "approval-details"));
    click(cx, "approval-details-toggle");
    assert!(has(cx, "approval-details"));

    // The question sits between the messages and the composer; Stop stays in the composer.
    let card = element_bounds(cx, "approval");
    let composer = element_bounds(cx, "composer");
    assert!(
        card.bottom() <= composer.top(),
        "{card:?} above {composer:?}"
    );
    assert!(has(cx, "stop"));
    // The transcript is unchanged.
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![format!("me: {}", a.prompt), "streaming: ".to_string()]
    );

    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
}

#[gpui::test]
fn approval_arriving_before_the_turn_starts_opens_with_its_new_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("email Alice");
    cx.simulate_keystrokes("enter");
    fx.commands();
    // The question and the busy snapshot overtake `TurnStarted`.
    fx.set_snapshot(busy_in("new1"));
    ask(&fx, vec![question("q1", "new1")]);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx), None);
    assert_eq!(prompt(&app, cx), None);
    let elsewhere = app.read_with(cx, |a, cx| {
        a.chat().read(cx).asking_elsewhere().map(str::to_string)
    });
    assert_eq!(elsewhere.as_deref(), Some("new1"));

    fx.start_user_turn("new1", "t-new1", "email Alice", RuntimeKind::Pi);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
    assert_eq!(prompt(&app, cx).map(|p| p.request), Some(key("q1")));
    assert!(has(cx, "stop"));
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_for_a_hidden_chat_is_announced_in_the_background_link(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    click(cx, &format!("conversation-{}", a.other_conversation));
    let mut scheduled = question("q1", &a.conversation);
    scheduled.scheduled = true;
    ask(&fx, vec![scheduled]);
    cx.run_until_parked();

    // Not drawn in the wrong chat: the link to the hidden reply says EVY is asking.
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
    assert_eq!(label(cx, "show-reply").as_deref(), Some("Answer EVY"));

    click(cx, "show-reply");
    assert_eq!(
        open_conversation(&app, cx).as_deref(),
        Some(a.conversation.as_str())
    );
    let shown = prompt(&app, cx).expect("shown once its chat is open");
    assert!(shown.scheduled, "a schedule started this work");
    assert!(!has(cx, "show-reply"));
}

#[gpui::test]
fn approval_shows_the_oldest_of_several_questions_with_a_count(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut second = question("q2", &a.conversation);
    second.question = a.second_question.clone();
    let mut third = question("q3", &a.conversation);
    third.question = a.third_question.clone();
    ask(
        &fx,
        vec![
            question("q1", &a.conversation),
            second.clone(),
            third.clone(),
        ],
    );
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!((shown.request, shown.more), (key("q1"), 2));

    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
    // The engine takes the first away: the next oldest follows, armed afresh.
    ask(&fx, vec![second, third]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(
        (shown.request, shown.question.as_str(), shown.more),
        (key("q2"), a.second_question.as_str(), 1)
    );
    assert_eq!(shown.answered, None);
    click(cx, &choice("q2", OwnerDecision::Approve));
    assert!(fx.commands().is_empty(), "not armed yet");
    arm(cx);
    click(cx, &choice("q2", OwnerDecision::Remember));
    assert_eq!(fx.commands(), vec![resolve("q2", OwnerDecision::Remember)]);
}

#[gpui::test]
fn approval_repeat_clicks_send_one_answer_until_a_snapshot_resolves_it(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    let approve = choice("q1", OwnerDecision::Approve);
    assert!(!disabled(cx, &approve));
    click(cx, &approve);
    click(cx, &approve);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
    for decision in [
        OwnerDecision::Approve,
        OwnerDecision::Remember,
        OwnerDecision::Decline,
    ] {
        assert!(disabled(cx, &choice("q1", decision)));
    }
    assert_eq!(
        prompt(&app, cx).unwrap().answered,
        Some(OwnerDecision::Approve)
    );

    // A snapshot that still lists it (the engine has not handled the answer yet) keeps it locked.
    fx.set_snapshot(|s| s.counts.turns += 1);
    cx.run_until_parked();
    click(cx, &approve);
    assert!(fx.commands().is_empty());
    assert!(disabled(cx, &approve));

    // Resolved: the question goes away.
    ask(&fx, Vec::new());
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
}

#[gpui::test]
fn approval_decline_sends_a_rejection_and_the_turn_continues(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
    ask(&fx, Vec::new());
    fx.send(Event::Chunk {
        conversation_id: a.conversation.clone(),
        kind: ChunkKind::Message,
        text: "I won't send it.".into(),
    });
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            format!("me: {}", a.prompt),
            "streaming: I won't send it.".to_string()
        ]
    );
}

#[gpui::test]
fn approval_stop_while_a_question_waits_cancels_the_turn_without_answering(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    assert!(
        reason.is_some_and(|r| r.contains("waiting for my answer")),
        "the composer points at the question"
    );
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    // Stop cancels the turn and every question it asked.
    ask(&fx, Vec::new());
    fx.send(Event::TurnFailed {
        conversation_id: a.conversation.clone(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(fx.commands().is_empty());
}

/// Move keyboard focus through the window until it reaches `id`.
fn focus(cx: &mut VisualTestContext, id: &str) {
    let target = gpui::SharedString::from(id.to_string());
    for _ in 0..ap().focus_attempts {
        let focused = cx.update(|window, cx| {
            window.render_frame(cx);
            window.find(target.clone()).focused() == Some(true)
        });
        if focused {
            return;
        }
        cx.update(Window::focus_next);
    }
    panic!("keyboard focus never reached {id}");
}

#[gpui::test]
fn approval_replaced_while_its_button_has_focus_cannot_be_answered_by_a_stale_press(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    let old = choice("q1", OwnerDecision::Approve);
    focus(cx, &old);
    let old_bounds = element_bounds(cx, &old);

    // The engine withdraws q1 and asks q2 in its place.
    let mut next = question("q2", &a.conversation);
    next.question = a.second_question.clone();
    ask(&fx, vec![next]);
    cx.run_until_parked();
    let new = choice("q2", OwnerDecision::Approve);
    assert!(!has(cx, &old));
    assert_eq!(
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.find(gpui::SharedString::from(new.clone())).focused()
        }),
        Some(false),
        "focus does not move to the new question's button"
    );
    // The keys that would have pressed the old button, and a click where it was.
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("space");
    cx.simulate_click(old_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    click(cx, &new);
    assert!(
        fx.commands().is_empty(),
        "nothing answers q2 before it arms"
    );

    arm(cx);
    click(cx, &new);
    assert_eq!(fx.commands(), vec![resolve("q2", OwnerDecision::Approve)]);
}

#[gpui::test]
fn approval_enter_in_the_composer_never_answers(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    cx.simulate_input("yes, send it");
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert_eq!(composer_text(&app, cx), "yes, send it");
    assert_eq!(prompt(&app, cx).unwrap().answered, None);

    // Even with nothing running, Enter sends a prompt, not an answer.
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    fx.send(Event::TurnFailed {
        conversation_id: a.conversation.clone(),
        error: "x".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    let sent = fx.commands();
    assert!(
        sent.iter()
            .all(|c| !matches!(c, Command::ResolvePermission { .. })),
        "{sent:?}"
    );
}

#[gpui::test]
fn approval_with_clipped_details_offers_only_decline(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut clipped = question("q1", &a.conversation);
    clipped.details_clipped = true;
    ask(&fx, vec![clipped]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert!(shown.clipped);
    assert_eq!(
        shown.choices.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
        vec![OwnerDecision::Decline]
    );
    assert!(shown.covers.contains("can't show"), "{}", shown.covers);
    assert!(!has(cx, &choice("q1", OwnerDecision::Approve)));
    assert!(!has(cx, &choice("q1", OwnerDecision::Remember)));
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_at_high_risk_offers_no_remember_choice(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut risky = question("q1", &a.conversation);
    risky.risk = ApprovalRisk::High;
    ask(&fx, vec![risky]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(
        shown.choices.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
        vec![OwnerDecision::Approve, OwnerDecision::Decline]
    );
    assert!(
        shown.covers.contains("only this action"),
        "{}",
        shown.covers
    );
    assert!(!has(cx, &choice("q1", OwnerDecision::Remember)));
}

#[gpui::test]
fn approval_long_preview_scrolls_and_never_clips_the_buttons(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut long = question("q1", &a.conversation);
    long.details = vec![a.long.line.as_str(); a.long.lines].join("\n");
    long.effect[1].value = vec![a.effect[1].value.as_str(); a.long.message_repeats].join(" ");
    ask(&fx, vec![long]);
    cx.run_until_parked();
    // The long message pushes "Show details" down the question's own scroll.
    assert!(!visible(cx, "approval-details-toggle"));
    scroll_down(cx, "approval-body");
    click(cx, "approval-details-toggle");
    assert!(has(cx, "approval-details"));

    let window = cx.update(|window, _| window.viewport_size());
    let card = element_bounds(cx, "approval");
    let chat = element_bounds(cx, "chat");
    let limit = chat.size.height.as_f32() * desktop().chat.approval.max_height_fraction;
    assert!(
        card.size.height.as_f32() <= limit + 1.,
        "the question keeps to its share: {card:?} in {chat:?}"
    );
    let body = element_bounds(cx, "approval-body");
    let details = element_bounds(cx, "approval-details");
    assert!(
        details.bottom() > body.bottom(),
        "the details scroll inside"
    );
    let composer = element_bounds(cx, "composer");
    for decision in [
        OwnerDecision::Approve,
        OwnerDecision::Remember,
        OwnerDecision::Decline,
    ] {
        let button = element_bounds(cx, &choice("q1", decision));
        assert!(
            button.top() >= body.bottom() - px(1.)
                && button.bottom() <= composer.top()
                && button.bottom() <= window.height
                && button.right() <= window.width,
            "{decision:?} button {button:?} must stay visible below {body:?}"
        );
    }
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_escapes_control_characters_visibly(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let c = &a.control;
    let mut tricky = question("q1", &a.conversation);
    tricky.question = c.question.clone();
    tricky.effect[0].value = c.value.clone();
    tricky.details = c.details.clone();
    ask(&fx, vec![tricky]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(shown.question, c.question_shown);
    assert_eq!(shown.facts[0].1, c.value_shown);
    assert_eq!(shown.details.as_deref(), Some(c.details_shown.as_str()));
    for text in [&shown.question, &shown.facts[0].1] {
        assert!(!text.chars().any(char::is_control), "{text:?}");
    }
}

#[gpui::test]
fn approval_delivery_failure_is_shown_without_a_retry(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    // The engine's command channel closed.
    drop(std::mem::replace(
        &mut fx.commands,
        mpsc::unbounded_channel().1,
    ));
    click(cx, &choice("q1", OwnerDecision::Approve));
    let shown = prompt(&app, cx).unwrap();
    assert!(shown.undelivered);
    assert_eq!(shown.answered, Some(OwnerDecision::Approve));
    assert!(has(cx, "approval-status"));
    for decision in [OwnerDecision::Approve, OwnerDecision::Decline] {
        assert!(disabled(cx, &choice("q1", decision)));
    }
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert!(prompt(&app, cx).unwrap().undelivered);
}

#[gpui::test]
fn approval_clears_when_the_engine_stops(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    assert!(prompt(&app, cx).is_some());
    // The event stream ends: nothing can take an answer any more.
    fx.events = mpsc::unbounded_channel().0;
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
}

#[gpui::test]
fn approval_clears_when_the_window_closes(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    assert!(!cx.simulate_close());
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
    drop(fx.done.take());
}

#[gpui::test]
fn approval_grants_are_listed_in_plain_words_and_revoked_once(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let before = rows(&app, cx);
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    assert!(!has(cx, "permissions"));
    click(cx, "toggle-permissions");
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).permissions_open()));
    let all = grants();
    // Plain words from the fixture, not the renderer's formatter (a swapped label would still
    // be unique and would still match that formatter).
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can take email actions · alice@example.com")
    );
    assert_eq!(all[0].account.as_deref(), Some("alice@example.com"));
    assert_eq!(
        label(cx, "grant-1").as_deref(),
        Some("EVY can see documents · Trip planning folder")
    );
    assert_eq!(all[1].scope.as_deref(), Some("Trip planning folder"));

    let revoke = format!("revoke-{}", all[0].id);
    click(cx, &revoke);
    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: all[0].id.clone()
        }]
    );
    assert!(disabled(cx, &revoke));
    let remaining = all[1..].to_vec();
    fx.set_snapshot(move |s| s.grants = remaining);
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can see documents · Trip planning folder")
    );
    assert_eq!(rows(&app, cx), before, "never added to the transcript");
    click(cx, "close-permissions");
    assert!(!has(cx, "permissions"));
}

#[gpui::test]
fn approval_history_tells_declined_completed_and_uncertain_apart(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let before = rows(&app, cx);
    click(cx, "toggle-permissions");
    let lines = history();
    fx.history.set_permissions(lines.clone());
    fx.history.take_asked();
    click(cx, "show-history");
    assert_eq!(fx.history.take_asked(), vec![Asked::Permissions]);
    assert!(fx.commands().is_empty());
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .chat()
            .read(cx)
            .permission_history()
            .map(<[AuditView]>::to_vec)),
        Some(lines.clone())
    );
    assert_eq!(
        lines.iter().map(|l| l.outcome).collect::<Vec<_>>(),
        vec![
            AuditOutcome::Denied,
            AuditOutcome::Completed,
            AuditOutcome::Unknown
        ]
    );
    let expected = [
        format!("Declined: {}", lines[0].summary),
        format!("Done: {}", lines[1].summary),
        format!("Not sure it happened: {}", lines[2].summary),
    ];
    for (i, expected) in expected.iter().enumerate() {
        assert_eq!(
            label(cx, &format!("history-{i}")).as_deref(),
            Some(expected.as_str()),
            "outcome {i}"
        );
        // A check EVY added on its own is marked; the table's are not.
        assert_eq!(
            has(cx, &format!("history-{i}-added")),
            lines[i].added_by_evy,
            "outcome {i}"
        );
    }
    assert!(lines.iter().any(|l| l.added_by_evy));
    assert_eq!(rows(&app, cx), before, "never added to the transcript");
    assert!(
        !summary(&rows(&app, cx))
            .iter()
            .any(|r| lines.iter().any(|l| r.contains(&l.summary)))
    );
}

fn shown_history(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<Vec<AuditView>> {
    app.read_with(cx, |a, cx| {
        a.chat()
            .read(cx)
            .permission_history()
            .map(<[AuditView]>::to_vec)
    })
}

#[gpui::test]
fn approval_revoke_failure_can_be_retried(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    click(cx, "toggle-permissions");
    let grant = grants()[0].id.clone();
    let revoke = format!("revoke-{grant}");
    let error = format!("revoke-error-{grant}");
    click(cx, &revoke);
    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: grant.clone()
        }]
    );
    assert!(disabled(cx, &revoke));

    fx.send(Event::GrantRevoked {
        grant: grant.clone(),
        outcome: RevokeOutcome::Failed {
            message: "The write failed.".to_owned(),
        },
    });
    cx.run_until_parked();
    assert!(!disabled(cx, &revoke), "a failed write can be retried");
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can take email actions · alice@example.com"),
        "the grant stays until a snapshot drops it"
    );
    assert_eq!(label(cx, &error).as_deref(), Some("The write failed."));

    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: grant.clone()
        }]
    );
    fx.send(Event::GrantRevoked {
        grant,
        outcome: RevokeOutcome::Revoked,
    });
    cx.run_until_parked();
    assert!(!disabled(cx, &revoke));
    assert!(!has(cx, &error));
    assert!(has(cx, &revoke), "removal waits for the snapshot");
    let remaining: Vec<_> = grants().into_iter().skip(1).collect();
    fx.set_snapshot(move |s| s.grants = remaining);
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
}

#[gpui::test]
fn approval_revoke_refresh_failure_says_the_withdrawal_committed(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    click(cx, "toggle-permissions");
    let grant = grants()[0].id.clone();
    let revoke = format!("revoke-{grant}");
    click(cx, &revoke);
    let _ = fx.commands();
    fx.send(Event::GrantRevoked {
        grant: grant.clone(),
        outcome: RevokeOutcome::RefreshFailed {
            message: "The withdrawal succeeded but the list could not refresh.".to_owned(),
        },
    });
    fx.set_snapshot(|s| s.grants.retain(|row| row.id != grant));
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
    assert_eq!(
        label(cx, "grants-refresh-error").as_deref(),
        Some("The withdrawal succeeded but the list could not refresh.")
    );
}

#[gpui::test]
fn approval_history_failure_can_be_retried(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    click(cx, "toggle-permissions");
    fx.history.hold();
    click(cx, "show-history");
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
    fx.history.fail("EVY couldn't load what it has done.");
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), None);
    assert_eq!(
        label(cx, "permission-history-error").as_deref(),
        Some("EVY couldn't load what it has done.")
    );
    assert!(!has(cx, "permission-history-empty"));

    click(cx, "show-history");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), Some(Vec::new()));
    assert_eq!(
        label(cx, "permission-history-empty").as_deref(),
        Some("EVY hasn't asked for anything yet.")
    );
    assert!(!has(cx, "permission-history-error"));
}

#[gpui::test]
fn approval_history_reply_after_reopening_is_ignored(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    click(cx, "toggle-permissions");
    fx.history.hold();
    click(cx, "show-history");
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
    click(cx, "close-permissions");
    click(cx, "toggle-permissions");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), None);
    assert!(!has(cx, "permission-history-empty"));
    assert!(!has(cx, "permission-history-error"));

    click(cx, "show-history");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), Some(Vec::new()));
}

#[gpui::test]
fn approval_history_read_leaves_stop_responsive(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    fx.history.hold();
    click(cx, "toggle-permissions");
    click(cx, "show-history");
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
    assert!(has(cx, "stop"));
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
}

// ---- history ordering (held replies) ------------------------------------------------------------

fn title(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    chat(app, cx, |c| c.title().to_string())
}

fn load_error(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<String> {
    chat(app, cx, |c| c.load_error().map(str::to_string))
}

fn has_pending(app: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    chat(app, cx, evy_desktop::chat_view::ChatView::has_pending)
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
    // One read in flight: B waits for A's.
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
fn a_peer_turn_and_then_my_commit_each_replace_nothing_twice(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("what next?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t3", "what next?", RuntimeKind::Pi);
    fx.send(message("c1", "Let me"));
    cx.run_until_parked();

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
    let mut shown = vec![
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "streaming: Let me check",
    ];
    assert_eq!(summary(&rows(&app, cx)), shown, "once, above the stream");
    assert!(chat(
        &app,
        cx,
        evy_desktop::chat_view::ChatView::is_replying
    ));

    // My commit's StoreChanged comes before TurnFinished.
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
    fx.send(finished("c1", "t3"));
    cx.run_until_parked();
    shown[5] = "evy[Pi]: Let me check.";
    assert_eq!(summary(&rows(&app, cx)), shown);
    assert!(!chat(
        &app,
        cx,
        evy_desktop::chat_view::ChatView::is_replying
    ));
    assert!(!has_pending(&app, cx));
}

#[gpui::test]
fn a_finish_before_a_stale_read_keeps_the_pair_until_a_fresh_read(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("two?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.history.hold();
    fx.start_user_turn("c1", "t2", "two?", RuntimeKind::Pi);
    fx.send(message("c1", "Answer two"));
    fx.send(finished("c1", "t2"));
    cx.run_until_parked();

    // The read asked at the start answers from before the commit.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: two?",
            "evy[Pi]: Answer two"
        ]
    );
    assert!(has_pending(&app, cx));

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
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: two?",
            "evy[Pi]: Answer two."
        ]
    );
    assert!(!has_pending(&app, cx));
}

#[gpui::test]
fn a_scheduled_run_filtered_from_history_retires_its_pending_pair(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    // A schedule run streams and finishes while its start's read is out.
    fx.scheduled_start("c1", "ts-a", "daily summary");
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

    // A read from before the finish cannot retire it.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));

    // The peer's run of the same occurrence won.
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
fn a_failed_partial_outlives_refreshes_and_late_replies(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    cx.simulate_input("retry");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t2", "retry", RuntimeKind::Pi);
    fx.send(message("c1", "Half"));
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "the model stopped.".into(),
        cancelled: false,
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

    // The start's read answers late, then a refresh reads again.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), failed);
    fx.history.resume();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), failed);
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
    cx.run_until_parked();
    fx.history.take_asked();

    click(cx, "conversation-b");
    assert_eq!(fx.history.take_asked(), vec![open("b")]);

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
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("b")]);
}

#[gpui::test]
fn a_held_read_never_blocks_typing_or_quit(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert!(fx.history.held().contains(&open("c1")));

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
    fx.start_user_turn("c1", "t2", "draft", RuntimeKind::Pi);
    fx.send(message("c1", "Sure"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: hi", "evy[Pi]: hello", "me: draft", "streaming: Sure"]
    );

    cx.simulate_keystrokes("secondary-q");
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    fx.done.take().unwrap().send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    assert!(
        !fx.history.held().is_empty(),
        "quit never waited for the read"
    );
}
