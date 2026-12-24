//! Chat: header, messages, the streaming reply and the composer. Permission questions sit between the
//! messages and the composer, and the header opens the permissions panel. This module holds the
//! chat's state and the composer; `header`, `transcript`, `approval` and `permissions` draw the rest.
//!
//! State comes only from `Event`s, the `HostSnapshot` and the engine's history replies:
//! - the open conversation's saved turns are asked for (see `crate::history`) when it opens and
//!   on `StoreChanged`, `TurnStarted` and `TurnFinished`; a reply for another selection is dropped;
//! - the active (streaming) reply lives below the saved turns until its own turn id is saved.
//!   If `TurnFinished` comes first, the pair stays as a pending copy until a later read answers.

use std::collections::HashSet;

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{
    ChunkKind, Command, Commands, ConversationHistory, ConversationTurn, Event, HistoryRequest,
    HostSnapshot, PeerStatus, RuntimeState, SwitchStep, ToolView,
};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement, Pixels, Render, SharedString, StyleRefinement, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    v_flex,
};
use tokio::sync::mpsc::UnboundedSender;

mod approval;
mod header;
mod permissions;
mod question;
mod state;
mod transcript;

pub use question::{ApprovalPrompt, ApprovalQuestion, choice_id};
pub use state::Row;

use question::Approvals;
use state::Permissions;

use crate::chrome::WindowChrome as _;
use crate::history::{self, Requests};
use crate::settings::{AppAction, DesktopSettings, current};

fn content_max_width(settings: &DesktopSettings) -> Pixels {
    px(settings.layout.content_max_width)
}

fn debug_hint(settings: &DesktopSettings) -> String {
    settings
        .shortcut_hint(AppAction::ToggleDebugPanel)
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatEvent {
    OpenChanged(Option<String>),
}

#[derive(Debug)]
struct ActiveReply {
    conversation_id: String,
    /// The id the engine saves this turn under; its stored copy replaces the stream.
    turn_id: String,
    user_text: String,
    /// The title the engine derived for a new chat from this prompt.
    title: String,
    runtime: RuntimeKind,
    text: String,
    thinking: bool,
    /// Set by `TurnFailed`: why the reply ended without being stored.
    failure: Option<(String, bool)>,
    scheduled: bool,
    tools: Vec<ToolView>,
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view flags, not one state"
)]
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
    /// Replies of the open chat that finished before a read showed their saved copy.
    pending: Vec<ConversationTurn>,
    active: Option<ActiveReply>,
    requests: Requests,
    /// The read in flight and its follow-ups; dropped on close.
    loading: Option<Task<()>>,
    scroll_on_load: bool,
    /// I sent a prompt with no conversation open; the next `TurnStarted` opens its conversation.
    awaiting_new: bool,
    /// A prompt I sent that the engine has not answered with `TurnFinished` or `TurnFailed` yet.
    /// Holds further sends until then (the `Busy` snapshot may arrive after a second Enter).
    sending: bool,
    /// A prompt the engine refused before it started (not tied to a reply).
    notice: Option<String>,
    load_error: Option<String>,
    engine: EngineLink,
    debug_open: bool,
    rows: Vec<Row>,
    /// How many of `rows`, from the start, show saved and pending turns; the active reply's follow.
    saved_rows: usize,
    approvals: Approvals,
    permissions: Permissions,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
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
        let lines = settings.chat.composer_lines;
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(lines.min, lines.max)
                .submit_on_enter(true)
                .placeholder("Message EVY")
        });
        composer.update(cx, |state, cx| state.focus(window, cx));
        let subscriptions = vec![cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send_from_composer(window, cx),
                InputEvent::Change => cx.notify(),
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
            pending: Vec::new(),
            active: None,
            requests: Requests::new(false),
            loading: None,
            scroll_on_load: false,
            awaiting_new: false,
            sending: false,
            notice: None,
            load_error: None,
            engine: EngineLink::Open,
            debug_open: false,
            rows: Vec::new(),
            saved_rows: 0,
            approvals: Approvals::default(),
            permissions: Permissions::default(),
            scroller,
            composer,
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

    pub fn title(&self) -> SharedString {
        let title = self.open.as_ref().and_then(|_| {
            self.saved_title
                .clone()
                .or_else(|| self.visible_active().map(|a| a.title.clone()))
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
        self.visible_active().is_some_and(|a| a.failure.is_none())
    }

    pub fn disabled_reason(&self) -> Option<SharedString> {
        let s = &self.snapshot;
        if self.engine == EngineLink::Closing {
            return Some("EVY is closing.".into());
        }
        if self.engine == EngineLink::Gone {
            return Some("EVY closed. Open EVY again to send.".into());
        }
        // While the target prepares, the current runtime keeps answering; after that, admission
        // is closed until the switch commits.
        if let Some(switch) = &s.switch
            && switch.error.is_none()
            && !s.can_send()
        {
            let (verb, who) = match switch.step {
                SwitchStep::RollBack => ("going back to", switch.from),
                _ => ("switching to", switch.to),
            };
            return Some(format!("EVY is {verb} {who}. You can send once it's done.").into());
        }
        let runtime = s.runtime.kind;
        let reason = match &s.runtime.state {
            RuntimeState::Ready if s.active_turn.is_some() || self.sending => {
                Some("EVY is still replying. You can send once it's done.".to_string())
            }
            RuntimeState::Ready => None,
            RuntimeState::Busy => {
                if self.shown_question().is_some() {
                    Some("EVY is waiting for my answer above. Stop ends this reply.".into())
                } else if self.is_replying() {
                    Some("EVY is replying. Press Stop to end it early.".into())
                } else {
                    Some("EVY is replying in another chat. You can send once it's done.".into())
                }
            }
            RuntimeState::Stopped | RuntimeState::Starting | RuntimeState::Preparing { .. } => {
                Some(format!(
                    "EVY is getting {runtime} ready. You can send once it's done."
                ))
            }
            RuntimeState::Draining => {
                Some("EVY is finishing a reply before switching.".to_string())
            }
            RuntimeState::Failed { .. } => Some(format!(
                "{runtime} stopped working. Restart it from the debug panel ({}).",
                debug_hint(self.settings)
            )),
        };
        reason.map(Into::into)
    }

    fn can_send(&self) -> bool {
        self.disabled_reason().is_none()
    }

    fn visible_active(&self) -> Option<&ActiveReply> {
        self.active
            .as_ref()
            .filter(|a| self.open.as_deref() == Some(a.conversation_id.as_str()))
    }

    /// The conversation EVY is replying in when that reply is not on screen (it may not be stored
    /// yet, so the sidebar cannot open it).
    pub fn hidden_reply(&self) -> Option<&str> {
        self.active
            .as_ref()
            .filter(|a| a.failure.is_none() && self.open.as_deref() != Some(&a.conversation_id))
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
        self.snapshot = snapshot;
        if host_changed || names_changed {
            self.rebuild_rows(cx);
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
        self.awaiting_new = false;
        self.notice = None;
        self.select(id, cx);
        self.scroller.update(cx, |s, cx| {
            s.reset(self.rows.len(), cx);
            s.scroll_to_end(cx);
        });
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));

        cx.notify();
    }

    /// Make `id` the open chat. Another chat drops the old rows, pending replies and error and
    /// asks only for the new one. The active reply's buffer stays whichever chat is open.
    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.open == id {
            self.refresh(cx);
            self.sync_approvals(cx);
            return;
        }
        self.open = id;
        // A failed reply is not stored; it goes away once I look elsewhere.
        if self.active.as_ref().is_some_and(|a| {
            a.failure.is_some() && self.open.as_deref() != Some(&a.conversation_id)
        }) {
            self.active = None;
        }
        self.turns.clear();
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

    pub fn apply_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::TurnStarted {
                conversation_id,
                turn_id,
                user_text,
                runtime,
                scheduled,
                title,
            } => {
                let scheduled = *scheduled;
                self.active = Some(ActiveReply {
                    conversation_id: conversation_id.clone(),
                    turn_id: turn_id.clone(),
                    user_text: user_text.clone(),
                    title: title.clone(),
                    runtime: *runtime,
                    text: String::new(),
                    thinking: false,
                    failure: None,
                    scheduled,
                    tools: Vec::new(),
                });
                if !scheduled && self.awaiting_new && self.open.is_none() {
                    self.awaiting_new = false;
                    self.select(Some(conversation_id.clone()), cx);
                } else {
                    if self.open.as_deref() == Some(conversation_id.as_str()) {
                        self.refresh(cx);
                    }
                    self.rebuild_rows(cx);
                }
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
                        self.rebuild_active_rows(cx);
                    }
                }
            }
            Event::ScheduledRunFailed {
                conversation_id,
                error,
            } => {
                if self.open.as_deref() == Some(conversation_id) {
                    self.notice = Some(error.clone());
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
                    && active.failure.is_none()
                {
                    match kind {
                        ChunkKind::Message => active.text.push_str(text),
                        ChunkKind::Thought => active.thinking = true,
                    }
                    // A hidden chat only needs its buffer; the stored turns above did not change.
                    if self.open.as_deref() == Some(conversation_id.as_str()) {
                        self.rebuild_active_rows(cx);
                    }
                }
            }
            Event::TurnFinished {
                conversation_id,
                turn_id,
            } => {
                self.sending = false;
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
                        user_text: active.user_text,
                        assistant_text: active.text,
                        runtime: active.runtime,
                        scheduled: active.scheduled,
                        tool_activity: active.tools,
                    });
                }
                self.refresh(cx);
                self.rebuild_rows(cx);
            }
            Event::TurnFailed {
                conversation_id,
                error,
                cancelled,
            } => {
                self.sending = false;
                match self.active.as_mut() {
                    Some(active) if active.conversation_id == *conversation_id => {
                        active.failure = Some((error.clone(), *cancelled));
                    }
                    _ => {
                        // Refused before it started (e.g. busy, or a switch is draining).
                        self.awaiting_new = false;
                        self.notice = Some(error.clone());
                    }
                }
                self.rebuild_rows(cx);
            }
            Event::PromptRefused { .. } => {
                self.sending = false;
                self.awaiting_new = false;
                self.notice = Some("it is holding as many messages as it can.".into());
            }
            Event::StoreChanged => self.refresh(cx),
            Event::GrantRevoked { grant, outcome } => self.grant_revoked(grant, outcome, cx),
            Event::Log(_) => {}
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
        if self
            .commands
            .send(Command::prompt(self.open.clone(), text))
            .is_err()
        {
            self.notice = Some("EVY is not running.".into());
            cx.notify();
            return;
        }
        self.sending = true;
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.notice = None;
        if self.open.is_none() {
            self.awaiting_new = true;
        }
        if self.active.as_ref().is_some_and(|a| a.failure.is_some()) {
            self.active = None;
            self.rebuild_rows(cx);
        }
        cx.notify();
    }

    /// The engine's event stream ended: nothing will answer a prompt in flight any more.
    pub fn engine_stopped(&mut self, cx: &mut Context<Self>) {
        if self.engine == EngineLink::Open {
            self.engine = EngineLink::Gone;
        }
        self.sync_approvals(cx);
        if let Some(active) = self.active.as_mut().filter(|a| a.failure.is_none()) {
            active.failure = Some((history::engine_gone(), false));
            self.rebuild_rows(cx);
        }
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
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.failure.is_none() && saved.contains(a.turn_id.as_str()))
        {
            self.active = None;
        }
        self.saved_title = history.title;
        self.turns = history.turns;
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

    fn render_missed_schedule(&self) -> Option<impl IntoElement> {
        let missed = &self.snapshot.missed_schedules;
        let group = missed
            .iter()
            .find(|group| self.open.as_deref() == Some(group.conversation_id.as_str()))
            .or_else(|| missed.first())?;
        let t = &self.settings.theme;
        let count = group.occurrences.len();
        let message = if count == 1 {
            "A scheduled run was missed while EVY was offline.".into()
        } else if !group.capped {
            format!("{count} scheduled runs were missed while EVY was offline.")
        } else {
            "Many scheduled runs were missed while EVY was offline.".into()
        };
        let decision = |id, label, run| {
            let commands = self.commands.clone();
            let version = group.version.clone();
            Button::new(id)
                .small()
                .label(label)
                .on_click(move |_, _, _| {
                    commands.tell(Command::ResolveMissed {
                        version: version.clone(),
                        run,
                    });
                })
        };
        Some(
            v_flex()
                .mx(t.spacing.xxxl)
                .my(t.spacing.md)
                .p(t.spacing.lg)
                .rounded(t.radii.medium)
                .bg(t.palette.panel)
                .border(t.border_width)
                .border_color(t.palette.border)
                .gap(t.spacing.md)
                .text_size(t.text.normal)
                .child(message)
                .child(
                    div()
                        .truncate()
                        .text_color(t.palette.muted_foreground)
                        .child(group.prompt.clone()),
                )
                .child(
                    h_flex()
                        .gap(t.spacing.md)
                        .child(
                            decision(
                                "missed-run",
                                if count == 1 { "Run" } else { "Run once" },
                                true,
                            )
                            .primary(),
                        )
                        .child(decision(
                            "missed-skip",
                            if count == 1 { "Skip" } else { "Skip all" },
                            false,
                        )),
                ),
        )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.settings;
        let t = &settings.theme;
        let reason = self.disabled_reason();
        let stop = self.stop_available();
        let background = self.background_chat().map(|(_, asking)| asking);
        let empty = self.composer.read(cx).value().trim().is_empty();
        let asking_hint = (background == Some(true) && !stop)
            .then(|| SharedString::from("EVY is asking me something in another chat."));
        let hint: SharedString = match (&self.notice, &asking_hint, &reason) {
            (Some(n), _, _) => format!("EVY couldn't send that: {n}").into(),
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
        let send = (!stop && link.is_none()).then(|| {
            Button::new("send")
                .primary()
                .small()
                .label("Send")
                .disabled(reason.is_some() || empty)
                .on_click(cx.listener(|this, _, window, cx| this.send_from_composer(window, cx)))
        });
        let stop = stop.then(|| {
            Button::new("stop")
                .small()
                .label("Stop")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        });
        h_flex()
            .id("composer-pad")
            .test_support()
            .fit_on_double_click()
            .w_full()
            .flex_none()
            .justify_center()
            .px(t.spacing.xxxl)
            .pb(t.spacing.xxl)
            .pt(t.spacing.md)
            .child(
                v_flex()
                    .w_full()
                    .max_w(content_max_width(settings))
                    .gap(t.spacing.md)
                    .child(
                        v_flex()
                            .id("composer")
                            .test_support()
                            .block_mouse_except_scroll()
                            .w_full()
                            .rounded(t.radii.large)
                            .border(t.border_width)
                            .border_color(t.palette.border_strong)
                            .bg(t.palette.panel)
                            .px(t.spacing.xs)
                            .pt(t.spacing.xs)
                            .pb(t.spacing.md)
                            .child(
                                Textarea::new(&self.composer)
                                    .appearance(false)
                                    .text_size(t.text.message)
                                    .aria_label("Message EVY"),
                            )
                            .child(
                                h_flex()
                                    .pl(t.spacing.lg)
                                    .pr(t.spacing.xs)
                                    .gap(t.spacing.lg)
                                    .child(
                                        div()
                                            .id("composer-hint")
                                            .test_support()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(t.text.small)
                                            .text_color(hint_color)
                                            .child(hint),
                                    )
                                    .children(link)
                                    .children(send)
                                    .children(stop),
                            ),
                    ),
            )
    }

    fn render_empty_state(&self) -> impl IntoElement {
        let t = &self.settings.theme;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(t.spacing.md)
            .child(
                div()
                    .id("empty-title")
                    .test_support()
                    .block_mouse_except_scroll()
                    .text_size(self.settings.chat.empty_title_size)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.palette.foreground)
                    .child("Ask EVY anything."),
            )
            .child(
                div()
                    .block_mouse_except_scroll()
                    .text_size(t.text.normal)
                    .text_color(t.palette.muted_foreground)
                    .child("Replies come from a model running on this computer."),
            )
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
            .when(empty && self.open.is_none(), |el| {
                el.child(self.render_empty_state())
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
            .children(self.render_permissions(cx))
            .children(self.render_missed_schedule())
            .child(messages)
            .children(self.render_approval(cx))
            .child(self.render_composer(cx))
    }
}
