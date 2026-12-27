//! The app under test over fabricated engine parts, and the helpers more than one group uses.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use evy_contracts::os::Os;
use evy_contracts::record::{ConversationBody, RecordBody, RecordKind, TurnBody};
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::actions::FitScreen;
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::Row;
use evy_desktop::settings::{AppAction, DesktopSettings, desktop};
use evy_host::api::model::ModelState;
use evy_host::api::{
    ChunkKind, Command, Event, HostSnapshot, PeerState, PeerStatus, RuntimeState, WaitingPrompt,
};
use evy_host::engine::EngineHandle;
use evy_host::fresh::now_ms;
use evy_host::store::Store;
use gpui::{
    AnyView, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point,
    px,
};
use gpui_kit::component::Root;
use gpui_kit::test::TestWindowExt as _;
use tokio::sync::{mpsc, oneshot, watch};

use crate::fixture::{ap, me, peer};
use crate::history_support::FakeHistory;
pub(crate) use crate::prompts::waiting;

pub(crate) struct Harness {
    pub commands: mpsc::UnboundedReceiver<Command>,
    pub events: mpsc::UnboundedSender<Event>,
    pub snapshot: watch::Sender<HostSnapshot>,
    pub done: Option<oneshot::Sender<()>>,
    pub store: Arc<Store>,
    pub history: FakeHistory,
    _dir: tempfile::TempDir,
}

impl Harness {
    pub(crate) fn send(&self, event: Event) {
        self.events.send(event).unwrap();
    }

    /// Starts the turn `turn_id` for a message that did not wait.
    pub(crate) fn start_user_turn(
        &self,
        conversation_id: &str,
        turn_id: &str,
        text: &str,
        runtime: RuntimeKind,
    ) {
        let prompt = waiting(&format!("{turn_id}-message"), conversation_id, text);
        self.start_turn_of(&prompt, turn_id, runtime);
    }

    pub(crate) fn start_turn_of(
        &self,
        prompt: &WaitingPrompt,
        turn_id: &str,
        runtime: RuntimeKind,
    ) {
        let text = prompt.text.as_str();
        self.send(Event::TurnStarted {
            conversation_id: prompt.conversation_id.clone(),
            turn_id: turn_id.into(),
            message_id: Some(prompt.message_id.clone()),
            user_text: text.into(),
            runtime,
            scheduled: false,
            started_at_ms: now_ms(),
            title: evy_contracts::record::title_from_prompt(
                text,
                evy_host::config::Settings::defaults()
                    .engine()
                    .limits
                    .title_chars,
            ),
        });
    }

    pub(crate) fn scheduled_start(&self, conversation_id: &str, turn_id: &str, text: &str) {
        self.send(Event::TurnStarted {
            conversation_id: conversation_id.into(),
            turn_id: turn_id.into(),
            message_id: None,
            user_text: text.into(),
            runtime: RuntimeKind::Pi,
            scheduled: true,
            started_at_ms: now_ms(),
            title: text.into(),
        });
    }

    pub(crate) fn commands(&mut self) -> Vec<Command> {
        let mut out = Vec::new();
        while let Ok(c) = self.commands.try_recv() {
            out.push(c);
        }
        out
    }

    /// Types `text` in a new chat and sends it. Returns the id the app gave the chat.
    pub(crate) fn send_in_new_chat(&mut self, cx: &mut VisualTestContext, text: &str) -> String {
        cx.simulate_input(text);
        cx.simulate_keystrokes("enter");
        let mut sent = self.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let prompt = sent.remove(0);
        assert_eq!(prompt.text, text);
        prompt.conversation_id
    }

    /// The prompts sent. Fails on any other command.
    pub(crate) fn sent(&mut self) -> Vec<WaitingPrompt> {
        let sent = self.commands().into_iter().map(|command| match command {
            Command::SendPrompt(prompt) => prompt,
            other => panic!("not a prompt: {other:?}"),
        });
        sent.collect()
    }

    /// The prompts sent, all in the chat `conversation_id`.
    pub(crate) fn sent_in(&mut self, conversation_id: &str) -> Vec<String> {
        let sent = self.sent().into_iter().map(|prompt| {
            assert_eq!(prompt.conversation_id, conversation_id);
            prompt.text
        });
        sent.collect()
    }

    /// The prompts sent, each in a chat that is not saved.
    pub(crate) fn sent_in_new_chat(&mut self) -> Vec<String> {
        let sent = self.sent();
        for chat in sent.iter().map(|prompt| &prompt.conversation_id) {
            assert!(!chat.is_empty());
            assert!(self.store.conversation(chat).unwrap().is_none(), "{chat}");
        }
        sent.into_iter().map(|prompt| prompt.text).collect()
    }

    pub(crate) fn set_snapshot(&self, f: impl FnOnce(&mut HostSnapshot)) {
        self.snapshot.send_modify(f);
    }
}

pub(crate) fn ready_snapshot() -> HostSnapshot {
    let mut s = HostSnapshot::new(me(), "A", "/tmp/evy-a", RuntimeKind::Pi);
    s.runtime.state = RuntimeState::Ready;
    s.blocked = None;
    s.no_switch = None;
    s.model.state = ModelState::Ready;
    s.features = [(RuntimeKind::Pi, "0.0.36"), (RuntimeKind::Hermes, "1.1.1")]
        .map(|(kind, version)| (kind, kind.features_at(version).unwrap()))
        .into();
    let mut peer = PeerStatus::new(peer());
    peer.name = Some("B".into());
    peer.state = PeerState::Connected;
    s.peers = vec![peer];
    s
}

pub(crate) fn open_app(
    cx: &mut TestAppContext,
    snapshot: HostSnapshot,
) -> (Entity<AppView>, &mut VisualTestContext, Harness) {
    open_app_with_fit_probe(cx, snapshot, None)
}

pub(crate) fn binding(settings: &'static DesktopSettings, action: AppAction) -> &'static str {
    settings
        .keybindings
        .iter()
        .find(|b| b.action == action)
        .unwrap_or_else(|| panic!("{action:?} has no key binding"))
        .keys
        .as_str()
}

/// The packaged settings for `os` with `adjust` applied, validated and kept for the test's
/// lifetime. `adjust` sees the file, including the per-OS dictionaries, before they resolve.
pub(crate) fn settings_with(
    os: Os,
    adjust: impl FnOnce(&mut serde_json::Value),
) -> &'static DesktopSettings {
    let mut doc: serde_json::Value =
        serde_json::from_str(evy_desktop::settings::DESKTOP_JSON).unwrap();
    adjust(&mut doc);
    let settings = DesktopSettings::parse_for(&doc.to_string(), os).unwrap();
    settings.validate().unwrap();
    Box::leak(Box::new(settings))
}

pub(crate) fn open_app_with<'a>(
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

pub(crate) fn open_app_with_fit_probe(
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

pub(crate) fn open_app_holding_history(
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
    let (handle, fixture) = fake_engine(cx, snapshot);
    if hold_history {
        fixture.history.hold();
    }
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
    (app.unwrap(), vcx, fixture)
}

/// The channel ends of an engine that is not there, and the test's side of them.
pub(crate) fn fake_engine(cx: &TestAppContext, snapshot: HostSnapshot) -> (EngineHandle, Harness) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        Store::create(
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
    let handle = EngineHandle {
        commands: evy_host::api::Commands::new(commands_tx),
        events: events_rx,
        snapshot: snapshot_rx,
        history: history_tx,
        done: done_rx,
    };
    let fixture = Harness {
        commands: commands_rx,
        events: events_tx,
        snapshot: snapshot_tx,
        done: Some(done_tx),
        store,
        history,
        _dir: dir,
    };
    (handle, fixture)
}

pub(crate) fn add_conversation(store: &Store, origin: &str, id: &str, title: &str, at: i64) {
    let body = RecordBody::Conversation(ConversationBody {
        id: id.into(),
        title: title.into(),
        created_at_ms: at,
    });
    store
        .append_local(origin, RecordKind::Conversation, id, body.to_value())
        .unwrap();
}

#[expect(
    clippy::too_many_arguments,
    reason = "a test helper that spells out every column of a turn"
)]
pub(crate) fn add_turn(
    store: &Store,
    origin: &str,
    conversation: &str,
    id: &str,
    user: &str,
    reply: &str,
    runtime: RuntimeKind,
    at: i64,
) {
    let body = turn_body(conversation, id, user, reply, runtime, at);
    save_turn(store, origin, body);
}

/// A turn as it is saved, without tool calls or steering messages.
pub(crate) fn turn_body(
    conversation: &str,
    id: &str,
    user: &str,
    reply: &str,
    runtime: RuntimeKind,
    at: i64,
) -> TurnBody {
    TurnBody {
        id: id.into(),
        conversation_id: conversation.into(),
        parent_turn_id: None,
        runtime,
        model: ready_snapshot().model.model,
        user_text: user.into(),
        assistant_text: reply.into(),
        tool_activity: Vec::new(),
        steering: Vec::new(),
        scheduled: None,
        started_at_ms: at - 500,
        completed_at_ms: at,
    }
}

pub(crate) fn save_turn(store: &Store, origin: &str, body: TurnBody) {
    let id = body.id.clone();
    let body = RecordBody::Turn(body);
    store
        .append_local(origin, RecordKind::Turn, &id, body.to_value())
        .unwrap();
}

pub(crate) fn rows(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<Row> {
    app.read_with(cx, |app, cx| app.chat().read(cx).rows().to_vec())
}

pub(crate) fn composer_text(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    app.read_with(cx, |app, cx| {
        app.chat().read(cx).composer().read(cx).value().to_string()
    })
}

pub(crate) fn open_conversation(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
) -> Option<String> {
    app.read_with(cx, |app, cx| {
        app.chat().read(cx).open_conversation().map(str::to_string)
    })
}

pub(crate) fn open_ferry_plans(fx: &Harness, cx: &mut VisualTestContext) {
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

pub(crate) fn message(conversation_id: &str, text: &str) -> Event {
    Event::Chunk {
        conversation_id: conversation_id.into(),
        kind: ChunkKind::Message,
        text: text.into(),
    }
}

pub(crate) fn finished(conversation_id: &str, turn_id: &str) -> Event {
    Event::TurnFinished {
        conversation_id: conversation_id.into(),
        turn_id: turn_id.into(),
    }
}

pub(crate) fn click(cx: &mut VisualTestContext, id: &str) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| window.click(id, cx));
    cx.run_until_parked();
}

pub(crate) fn summary(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| match r {
            Row::Mine {
                text,
                waiting: Some(_),
                ..
            } => format!("queued: {text}"),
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
            Row::Message(message) => format!("message: {}", message.text),
            Row::Notice { text, .. } => format!("notice: {text}"),
        })
        .collect()
}

pub(crate) fn busy_in(conversation: &str) -> impl FnOnce(&mut HostSnapshot) {
    let conversation = conversation.to_string();
    move |s| {
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(evy_host::api::ActiveTurn {
            stage: evy_host::api::TurnStage::Sent,
            conversation_id: conversation,
            message_id: None,
            runtime: RuntimeKind::Pi,
            user_text: String::new(),
            started_at_ms: 0,
            cancelling: false,
            scheduled: false,
        });
    }
}

pub(crate) fn has(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, _| window.try_find(id).is_some())
}

pub(crate) fn element_bounds(cx: &mut VisualTestContext, id: &str) -> gpui::Bounds<gpui::Pixels> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).bounds()
    })
}

pub(crate) fn drag_divider(cx: &mut VisualTestContext, id: &'static str, to_x: f32) {
    cx.update(|window, cx| {
        window.render_frame(cx);
        let from = window.find(id).bounds().center();
        window.drag(from, point(px(to_x), from.y), cx);
    });
}

pub(crate) fn disabled(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).disabled() == Some(true)
    })
}

pub(crate) fn label(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).label().map(str::to_string)
    })
}

pub(crate) fn replying_in_trip(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
    fx: &mut Harness,
) {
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
