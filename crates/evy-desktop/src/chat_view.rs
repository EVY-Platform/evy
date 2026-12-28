//! Chat: header, messages, the streaming reply and the composer. Permission questions sit between the
//! messages and the composer, and the header opens the permissions panel. This module holds the
//! chat's state and the composer; `header`, `parts`, `transcript`, `reply`, `message`, `waiting`,
//! `approval` and `permissions` draw the rest.
//!
//! State comes only from `Event`s, the `HostSnapshot` and the engine's history replies:
//! - the open conversation's saved turns are asked for (see `crate::history`) when it opens and
//!   on `StoreChanged`, `TurnStarted` and `TurnFinished`; a reply for another selection is dropped;
//! - the active (streaming) reply lives below the saved turns until its own turn id is saved.
//!   If `TurnFinished` comes first, the pair stays as a pending copy until a later read answers.

use std::collections::HashSet;

use evy_contracts::messages::{EvyMessage, MessageKind, SettingsPage};
use evy_contracts::parts::REPAIR_TEXT;
use evy_host::api::{
    ChunkKind, Command, Commands, ConversationHistory, ConversationTurn, Event, HistoryRequest,
    HostSnapshot, PeerStatus, TurnStage, WaitingPrompt,
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, Render, SharedString, StyleRefinement, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants},
    input::{InputEvent, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    v_flex,
};
use tokio::sync::mpsc::UnboundedSender;

mod approval;
mod header;
mod message;
mod notices;
mod parts;
mod permissions;
mod question;
mod reply;
mod state;
mod transcript;
mod waiting;

pub use question::{ApprovalPrompt, ApprovalQuestion, choice_id};
pub use state::{Row, Waiting};

use notices::{CLOSING, not_sent};
use question::Approvals;
use state::{ActiveReply, EndedReply, PartsList, Permissions};

use crate::chrome::WindowChrome as _;
use crate::composer;
use crate::drafts::Boxes;
use crate::format::first_message_title;
use crate::history::{self, Requests};
use crate::settings::{DesktopSettings, current};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatEvent {
    OpenChanged(Option<String>),
    BoxChanged,
    /// The box of this chat, which is not on screen, has this text now.
    BoxKept {
        chat: Option<String>,
        text: String,
    },
    Sent(WaitingPrompt),
    /// EVY took the message with this id, or gave it back. Can come more than once.
    Answered(String),
    /// A button of a message opens this page.
    OpenSettings(SettingsPage),
}

/// Whether anything still answers this view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineLink {
    Open,
    /// The window is closing. It stays so when the engine then stops.
    Closing,
    /// The engine's event stream ended ([`ChatView::engine_stopped`]): nothing answers any more, so
    /// the last snapshot (which may still say `Busy`) no longer describes EVY.
    Gone,
}

struct OpenRead {
    generation: u64,
    conversation_id: String,
    /// Length of the pending prefix this read can retire, including schedule runs filtered out
    /// of the saved turns. While the read is in flight, this generation only appends replies.
    pending_count: usize,
}

#[derive(Debug)]
pub struct ChatView {
    settings: &'static DesktopSettings,
    commands: Commands,
    history: UnboundedSender<HistoryRequest>,
    snapshot: HostSnapshot,
    open: Option<String>,
    /// The open chat's title from its last read (`None` until its record is saved).
    saved_title: Option<String>,
    turns: Vec<ConversationTurn>,
    /// What EVY said in the open chat, oldest first.
    messages: Vec<EvyMessage>,
    /// Replies of the open chat that finished before a read showed their saved copy.
    pending: Vec<ConversationTurn>,
    active: Option<ActiveReply>,
    /// Failed and stopped replies of any chat, oldest first.
    ended: Vec<EndedReply>,
    /// The ids of the messages of mine that an event told the fate of: started, taken by a running
    /// turn or refused. A snapshot that still has one waiting is behind. [`Self::follow_line`] drops
    /// them.
    told: HashSet<String>,
    requests: Requests,
    /// The read in flight and its follow-ups; dropped on close.
    loading: Option<Task<()>>,
    scroll_on_load: bool,
    /// The open chat got its id when I sent its first message here. While it has no rows it still
    /// looks like a new chat.
    begun_here: bool,
    /// Why a prompt did not start or a scheduled run failed (not tied to a reply).
    notice: Option<String>,
    load_error: Option<String>,
    engine: EngineLink,
    debug_open: bool,
    parts_list: PartsList,
    rows: Vec<Row>,
    /// How many of `rows` and of `messages`, from the start, are above the reply in progress: the
    /// turns that ended and what EVY said before one of them began. A chunk leaves them as they are.
    settled: (usize, usize),
    approvals: Approvals,
    permissions: Permissions,
    scroller: Entity<MessageScrollerState>,
    /// The box of the open chat.
    composer: Entity<TextareaState>,
    /// The boxes of the others.
    boxes: Boxes,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    pub fn new(
        commands: Commands,
        history: UnboundedSender<HistoryRequest>,
        snapshot: HostSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = current(cx);
        let composer = composer::input(settings, window, cx);
        let subscriptions = vec![cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send_from_composer(window, cx),
                InputEvent::Change => {
                    cx.emit(ChatEvent::BoxChanged);
                    cx.notify();
                }
                _ => {}
            },
        )];
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        ChatView {
            settings,
            commands,
            history,
            snapshot,
            open: None,
            saved_title: None,
            turns: Vec::new(),
            messages: Vec::new(),
            pending: Vec::new(),
            active: None,
            ended: Vec::new(),
            told: HashSet::new(),
            requests: Requests::new(false),
            loading: None,
            scroll_on_load: false,
            begun_here: false,
            notice: None,
            load_error: None,
            engine: EngineLink::Open,
            debug_open: false,
            parts_list: PartsList::Closed,
            rows: Vec::new(),
            settled: (0, 0),
            approvals: Approvals::default(),
            permissions: Permissions::default(),
            scroller,
            composer,
            boxes: Boxes::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn open_conversation(&self) -> Option<&str> {
        self.open.as_deref()
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn composer(&self) -> &Entity<TextareaState> {
        &self.composer
    }

    /// Puts `text` in the box, as if I had typed it.
    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        composer::set_text(&self.composer, text.to_owned(), window, cx);
        cx.notify();
    }

    pub(crate) fn boxes(&self) -> &Boxes {
        &self.boxes
    }

    /// Takes the boxes of the chats that are not open.
    pub(crate) fn set_boxes(&mut self, boxes: Boxes) {
        self.boxes = boxes;
    }

    /// The chats with an id that may have nothing but the text in their box, with that text.
    pub(crate) fn drafted_chats(&self, cx: &App) -> Vec<(String, String)> {
        let mut chats: Vec<(String, String)> = (self.boxes.chats())
            .map(|(chat, text)| (chat.to_owned(), text.to_owned()))
            .collect();
        let typed = self.composer.read(cx).value();
        if let Some(open) = self.open.clone().filter(|_| !typed.trim().is_empty()) {
            chats.push((open, typed.to_string()));
        }
        chats
    }

    /// No chat is open, and nothing is typed for a new one.
    pub(crate) fn is_unused(&self, cx: &App) -> bool {
        self.open.is_none() && self.composer.read(cx).value().trim().is_empty()
    }

    pub fn title(&self) -> SharedString {
        let title = self.open.as_ref().and_then(|_| {
            self.saved_title
                .clone()
                .or_else(|| {
                    let ended = || self.visible_ended().next_back().map(|ended| &ended.reply);
                    let reply = self.visible_active().or_else(ended)?;
                    Some(reply.title.clone())
                })
                .or_else(|| {
                    self.visible_waiting()
                        .next()
                        .map(|prompt| first_message_title(&prompt.text))
                })
                .or_else(|| {
                    let said = !self.messages.is_empty();
                    said.then(|| REPAIR_TEXT.messages.conversation.clone())
                })
        });
        title.unwrap_or_else(|| "New chat".into()).into()
    }

    /// Why the last read of the open chat failed (its rows stay, possibly stale).
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn is_replying(&self) -> bool {
        self.visible_active().is_some()
    }

    /// Whether the task in progress is paused: it waits for a part, or for my answer about a step of
    /// it. Stop still ends it.
    pub(crate) fn is_paused(&self) -> bool {
        (self.snapshot.active_turn.as_ref()).is_some_and(|turn| turn.stage == TurnStage::Paused)
    }

    /// Why I cannot send: nothing is there to take a message. Whatever holds the work back is no
    /// reason, as a message then waits.
    pub fn disabled_reason(&self) -> Option<SharedString> {
        match self.engine {
            EngineLink::Open => None,
            EngineLink::Closing => Some(CLOSING.into()),
            EngineLink::Gone => Some("EVY closed. Open EVY again to send.".into()),
        }
    }

    fn can_send(&self) -> bool {
        self.disabled_reason().is_none()
    }

    fn visible_active(&self) -> Option<&ActiveReply> {
        self.active
            .as_ref()
            .filter(|a| self.open.as_deref() == Some(a.conversation_id.as_str()))
    }

    /// The conversation EVY is replying in when that reply is not on screen.
    pub fn hidden_reply(&self) -> Option<&str> {
        self.active
            .as_ref()
            .filter(|a| self.open.as_deref() != Some(&a.conversation_id))
            .map(|a| a.conversation_id.as_str())
    }

    /// Whether Stop belongs in the composer: a reply streams in this chat, or EVY asks a question
    /// here while its turn runs (the question can arrive before the turn's first event).
    fn stop_available(&self) -> bool {
        self.is_replying()
            || (self.shown_question().is_some()
                && self
                    .snapshot
                    .active_turn
                    .as_ref()
                    .is_some_and(|turn| self.open.as_deref() == Some(&turn.conversation_id)))
    }

    /// A chat that needs me but is not on screen, and whether that is because EVY asks a question
    /// there (else EVY is replying there).
    fn background_chat(&self) -> Option<(&str, bool)> {
        self.asking_elsewhere()
            .map(|id| (id, true))
            .or_else(|| self.hidden_reply().map(|id| (id, false)))
    }

    /// A new host ID asks for the chat again (which turns are mine changed). A peer rename only
    /// relabels the cached turns.
    pub fn set_snapshot(&mut self, snapshot: HostSnapshot, cx: &mut Context<Self>) {
        let host_changed = snapshot.host_id != self.snapshot.host_id;
        let names_changed = !snapshot.peers.iter().map(peer_name).eq(self
            .snapshot
            .peers
            .iter()
            .map(peer_name));
        let moved = snapshot.waiting != self.snapshot.waiting
            || snapshot.active_turn != self.snapshot.active_turn;
        if moved {
            for prompt in &snapshot.waiting {
                cx.emit(ChatEvent::Answered(prompt.message_id.clone()));
            }
        }
        // What blocks is named under each waiting message, and changes at every step of a check.
        let line_changed = moved || snapshot.blocked != self.snapshot.blocked;
        self.follow_line(snapshot);
        if host_changed || names_changed {
            self.rebuild_rows(cx);
        } else if line_changed {
            self.rebuild_tail_rows(cx);
        }
        if host_changed {
            let generation = self.requests.retarget(self.open.is_some());
            self.dispatch(generation, cx);
        }
        self.sync_approvals(cx);
        cx.notify();
    }

    pub fn set_debug_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.debug_open = open;
        cx.notify();
    }

    pub fn set_closing(&mut self, cx: &mut Context<Self>) {
        self.engine = EngineLink::Closing;
        self.requests.close();
        self.loading = None;
        self.sync_approvals(cx);
        cx.notify();
    }

    /// Open a conversation (`None` = a new chat): the sidebar, New chat (button or keyboard) and
    /// Show reply all come here. Opening the chat already open asks for it again.
    pub fn open(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.notice = None;
        self.select(id, window, cx);
        self.scroller.update(cx, |s, cx| {
            s.reset(self.rows.len(), cx);
            s.scroll_to_end(cx);
        });
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));

        cx.notify();
    }

    /// Make `id` the open chat. Another chat drops the old rows, pending replies and error and
    /// asks only for the new one. The active reply's buffer stays whichever chat is open, and each chat
    /// keeps what is in its box.
    fn select(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.open == id {
            self.refresh(cx);
            self.sync_approvals(cx);
            return;
        }
        let left = std::mem::replace(&mut self.open, id);
        self.change_box(left.clone(), window, cx);
        if let Some(left) = left {
            self.drop_failed(&left);
        }
        self.begun_here = false;
        self.turns.clear();
        self.messages.clear();
        self.pending.clear();
        self.saved_title = None;
        self.load_error = None;
        self.scroll_on_load = self.open.is_some();
        let generation = self.requests.retarget(self.open.is_some());
        self.dispatch(generation, cx);
        self.rebuild_rows(cx);
        cx.emit(ChatEvent::OpenChanged(self.open.clone()));
        self.sync_approvals(cx);
    }

    pub fn apply_event(&mut self, event: &Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::TurnStarted {
                conversation_id,
                turn_id,
                user_text,
                runtime,
                scheduled,
                started_at_ms,
                title,
                message_id,
            } => {
                let reply = ActiveReply {
                    conversation_id: conversation_id.clone(),
                    turn_id: turn_id.clone(),
                    message_id: message_id.clone(),
                    started_at_ms: *started_at_ms,
                    user_text: user_text.clone(),
                    title: title.clone(),
                    runtime: *runtime,
                    text: String::new(),
                    thinking: false,
                    scheduled: *scheduled,
                    tools: Vec::new(),
                    steering: Vec::new(),
                };
                if let Some(id) = message_id {
                    cx.emit(ChatEvent::Answered(id.clone()));
                }
                self.start_reply(reply, cx);
            }
            Event::ToolActivity {
                conversation_id,
                activity,
            } => {
                if let Some(active) = self.active.as_mut()
                    && active.conversation_id == *conversation_id
                {
                    let slot = active.tools.iter_mut().find(|tool| tool.id == activity.id);
                    if let Some(tool) = slot {
                        *tool = activity.clone();
                    } else {
                        active.tools.push(activity.clone());
                    }
                    if self.open.as_deref() == Some(conversation_id) {
                        self.rebuild_tail_rows(cx);
                    }
                }
            }
            Event::ScheduledRunFailed {
                conversation_id,
                error,
            } => {
                if self.open.as_deref() == Some(conversation_id) {
                    self.notice = Some(not_sent(error));
                    self.rebuild_rows(cx);
                }
            }
            Event::Chunk {
                conversation_id,
                kind,
                text,
            } => {
                if let Some(active) = self.active.as_mut()
                    && active.conversation_id == *conversation_id
                {
                    match kind {
                        ChunkKind::Message => active.text.push_str(text),
                        ChunkKind::Thought => active.thinking = true,
                    }
                    // A hidden chat only needs its buffer; the stored turns above did not change.
                    if self.open.as_deref() == Some(conversation_id.as_str()) {
                        self.rebuild_tail_rows(cx);
                    }
                }
            }
            Event::TurnFinished {
                conversation_id,
                turn_id,
            } => {
                // Only the turn that finished ends the stream (not an earlier one's late finish).
                let finished = self
                    .active
                    .take_if(|a| a.conversation_id == *conversation_id && a.turn_id == *turn_id);
                if let Some(active) = finished
                    && self.open.as_deref() == Some(active.conversation_id.as_str())
                    && !self.turns.iter().any(|t| t.id == active.turn_id)
                {
                    // Saved, but not read yet: keep showing it until a later read answers.
                    self.pending.push(ConversationTurn {
                        id: active.turn_id,
                        origin: self.snapshot.host_id.clone(),
                        started_at_ms: active.started_at_ms,
                        user_text: active.user_text,
                        assistant_text: active.text,
                        runtime: active.runtime,
                        scheduled: active.scheduled,
                        tool_activity: active.tools,
                        steering: active.steering,
                    });
                }
                self.refresh(cx);
                self.rebuild_rows(cx);
            }
            Event::TurnFailed {
                conversation_id,
                error,
                cancelled,
                said,
                returned,
            } => {
                let active = self.active.as_ref();
                if active.is_some_and(|a| a.conversation_id == *conversation_id) {
                    self.end_reply(error.clone(), *cancelled, *said);
                } else {
                    // Refused before it started.
                    self.notice = Some(not_sent(error));
                }
                if let Some(text) = returned {
                    self.put_back(conversation_id, text, None, window, cx);
                }
                self.rebuild_rows(cx);
            }
            Event::PromptRefused {
                message_id,
                conversation_id,
                text,
                reason,
            } => {
                self.told.insert(message_id.clone());
                let why = notices::refusal(*reason);
                self.put_back(conversation_id, text, Some(why), window, cx);
                cx.emit(ChatEvent::Answered(message_id.clone()));
            }
            Event::PromptSteered {
                message_id,
                turn_id,
                message,
            } => self.steered(message_id, turn_id, message, cx),
            Event::MessageChanged(message) => self.message_changed(message, cx),
            Event::StoreChanged => self.refresh(cx),
            Event::GrantRevoked { grant, outcome } => self.grant_revoked(grant, outcome, cx),
            // The snapshot says how the part is.
            Event::Log(_) | Event::PartChecked(_) | Event::OpenPage(_) => {}
        }
        cx.notify();
    }

    fn send_from_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send() {
            return;
        }
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let prompt = WaitingPrompt::new(self.open.clone(), text);
        let new_chat = (self.open.is_none()).then(|| prompt.conversation_id.clone());
        if self
            .commands
            .send(Command::SendPrompt(prompt.clone()))
            .is_err()
        {
            self.notice = Some(not_sent("EVY is not running."));
            cx.notify();
            return;
        }
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.emit(ChatEvent::Sent(prompt));
        self.notice = None;
        if new_chat.is_some() {
            self.select(new_chat, window, cx);
            self.begun_here = true;
        }
        self.drop_last_failed();
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// The engine's event stream ended: nothing will answer a prompt in flight any more.
    pub fn engine_stopped(&mut self, cx: &mut Context<Self>) {
        if self.engine == EngineLink::Open {
            self.engine = EngineLink::Gone;
        }
        self.sync_approvals(cx);
        self.end_reply(history::engine_gone(), false, false);
        self.rebuild_rows(cx);
        cx.notify();
    }

    fn show_hidden_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.background_chat().map(|(id, _)| id.to_string()) {
            self.open(Some(id), window, cx);
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.commands.tell(Command::CancelTurn);
        cx.notify();
    }

    /// After a snapshot, opening a chat, the engine stopping or the window closing.
    fn sync_approvals(&mut self, cx: &mut Context<Self>) {
        self.sync_permissions();
        self.sync_question(cx);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let generation = self.requests.request();
        self.dispatch(generation, cx);
    }

    fn dispatch(&mut self, generation: Option<u64>, cx: &mut Context<Self>) {
        let Some(read) = self.next_read(generation) else {
            return;
        };
        let history = self.history.clone();
        self.loading = Some(history::spawn_reads(
            cx,
            read,
            move |read: &OpenRead| history::open(&history, read.conversation_id.clone()),
            Self::apply_history,
        ));
    }

    fn next_read(&self, generation: Option<u64>) -> Option<OpenRead> {
        Some(OpenRead {
            generation: generation?,
            conversation_id: self.open.clone()?,
            pending_count: self.pending.len(),
        })
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "the callback history::spawn_reads hands each read to"
    )]
    fn apply_history(
        &mut self,
        read: OpenRead,
        reply: Result<ConversationHistory, String>,
        cx: &mut Context<Self>,
    ) -> Option<OpenRead> {
        let done = self.requests.complete(read.generation);
        if done.current {
            match reply {
                Ok(history) => self.show_saved(&read, history, cx),
                // The rows I had for this chat stay; the error says they may be stale.
                Err(e) => {
                    self.load_error = Some(e);
                    cx.notify();
                }
            }
        }
        self.next_read(done.follow_up)
    }

    fn show_saved(
        &mut self,
        read: &OpenRead,
        history: ConversationHistory,
        cx: &mut Context<Self>,
    ) {
        let saved: HashSet<&str> = history.turns.iter().map(|t| t.id.as_str()).collect();
        // This answer supersedes replies pending when it was asked; later ones need their own id.
        drop(self.pending.drain(..read.pending_count));
        self.pending.retain(|p| !saved.contains(p.id.as_str()));
        // Only its own saved id ends the stream (`StoreChanged` may come before `TurnFinished`).
        self.active.take_if(|a| saved.contains(a.turn_id.as_str()));
        self.saved_title = history.title;
        self.turns = history.turns;
        self.messages = history.messages;
        self.load_error = None;
        self.rebuild_rows(cx);
        if std::mem::take(&mut self.scroll_on_load) {
            self.scroller.update(cx, |s, cx| {
                s.reset(self.rows.len(), cx);
                s.scroll_to_end(cx);
            });
        }
        cx.notify();
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings;
        let t = &settings.theme;
        let disabled = self.disabled_reason();
        let closed = disabled.is_some();
        // The message of a paused task, just above the box, says what does not work.
        // So does the message of a fix, which also has what I can do.
        let told = self.is_paused() && self.visible_active().is_some();
        let fix_here = |m: &EvyMessage| m.open && m.kind == MessageKind::Fix;
        let fix_told = self.messages.iter().any(fix_here);
        let trouble = || {
            let trouble = notices::trouble(&self.snapshot, settings, told);
            trouble.filter(|_| !fix_told).map(SharedString::from)
        };
        let reason = disabled.or_else(trouble);
        let stop = self.stop_available();
        let background = self.background_chat().map(|(_, asking)| asking);
        let empty = self.composer.read(cx).value().trim().is_empty();
        let asking_hint = if self.shown_question().is_some() {
            Some(SharedString::from(
                "EVY is waiting for my answer above. Stop ends this reply.",
            ))
        } else {
            (background == Some(true) && !stop)
                .then(|| "EVY is asking me something in another chat.".into())
        };
        let hint: SharedString = match (&self.notice, &asking_hint, &reason) {
            (Some(n), _, _) => n.clone().into(),
            (None, Some(a), _) => a.clone(),
            (None, None, Some(r)) => r.clone(),
            (None, None, None) => "Enter to send · Shift+Enter for a new line".into(),
        };
        let hint_color = if self.notice.is_some() {
            t.palette.red
        } else if reason.is_some() || asking_hint.is_some() {
            t.palette.yellow
        } else {
            t.palette.subtle_foreground
        };
        // The way to a chat that needs me. Stop lives with the reply; this takes me there.
        let link = background.map(|asking| {
            Button::new("show-reply")
                .small()
                .label(if asking { "Answer EVY" } else { "Show reply" })
                .when(asking, ButtonVariants::primary)
                .on_click(cx.listener(|this, _, window, cx| this.show_hidden_reply(window, cx)))
        });
        let send = Button::new("send")
            .primary()
            .small()
            .label("Send")
            .disabled(closed || empty)
            .on_click(cx.listener(|this, _, window, cx| this.send_from_composer(window, cx)));
        let stop = stop.then(|| {
            Button::new("stop")
                .small()
                .label("Stop")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        });
        let controls = link.into_iter().chain(stop).chain(Some(send));
        let controls: Vec<Button> = controls.collect();
        composer::frame(settings, &self.composer, hint, hint_color, controls)
    }
}

fn peer_name(p: &PeerStatus) -> (&str, Option<&str>) {
    (&p.id, p.name.as_deref())
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let t = &self.settings.theme;
        let empty = self.rows.is_empty();
        let messages = div()
            .id("chat-canvas")
            .test_support()
            .fit_on_double_click()
            .flex_1()
            .min_h_0()
            .when(empty && (self.open.is_none() || self.begun_here), |el| {
                el.child(composer::empty_chat(self.settings, Some(&self.snapshot)))
            })
            .when_some(self.load_error.clone(), |el, e| {
                el.child(
                    div()
                        .p(t.spacing.xl)
                        .block_mouse_except_scroll()
                        .text_size(t.text.small)
                        .text_color(t.palette.red)
                        .child(e),
                )
            })
            .when(!empty, |el| {
                el.child(
                    MessageScroller::new("messages", self.scroller.clone(), move |ix, _, cx| {
                        Self::render_row(&weak, ix, cx)
                    })
                    // Rows space themselves (a new exchange gets more room than a reply).
                    .with_row_style(StyleRefinement::default().pt(Pixels::ZERO).pb(Pixels::ZERO))
                    .with_bottom_fade(t.palette.background)
                    .size_full(),
                )
            });
        v_flex()
            .id("chat")
            .test_support()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(t.palette.background)
            .child(self.render_header(window, cx))
            .children(self.render_parts())
            .children(self.render_permissions(cx))
            .child(messages)
            .children(self.render_approval(cx))
            .child(self.render_composer(cx))
    }
}
