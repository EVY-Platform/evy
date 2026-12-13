//! Chat: header (conversation title, `Pi | Hermes` switcher, status line), messages (mine as
//! right-aligned bubbles, EVY's as markdown with a runtime tag and the origin host name when it
//! came from another host), the streaming reply with a Stop button, and the composer (Enter sends,
//! Shift+Enter adds a line; sending is disabled with a reason unless the runtime is `Ready`, and
//! while a prompt I sent is still unanswered). While EVY replies in a chat that is not on screen
//! (including a new chat that is not stored yet), the composer offers "Show reply" in place of Stop.
//! Empty state: "Ask EVY anything."
//!
//! State comes only from `Event`s, the `HostSnapshot` and `Store` reads:
//! - the open conversation's stored turns are re-read on `StoreChanged`, `TurnStarted` and
//!   `TurnFinished`;
//! - the active (streaming) reply lives below the stored turns until `TurnFinished`, or until a
//!   new turn from this host shows up in the store (one turn at a time per host, so that is it).

use std::collections::HashSet;
use std::sync::Arc;

use evy_host::api::{
    ChunkKind, Command, Event, HostSnapshot, ModelState, PeerStatus, RuntimeState, SwitchStep,
    ToolActivity,
};
use evy_host::runtime::RuntimeKind;
use evy_host::store::{Store, TurnRow};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, WeakEntity,
    Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    text::TextView,
    v_flex,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::ToggleDebugPanel;
use crate::chrome::WindowChrome as _;
use crate::format::short_id;
use crate::settings::{ChatSettings, desktop};
use crate::theme::{palette, space, text_sizes, theme};

fn settings() -> &'static ChatSettings {
    &desktop().chat
}

/// Readable width of the message column and composer.
fn content_max_width() -> Pixels {
    px(desktop().layout.content_max_width)
}

/// One rendered row of the message list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// My message (right-aligned bubble).
    Mine {
        key: SharedString,
        text: SharedString,
        scheduled: bool,
    },
    /// A stored reply. `from` is the origin host's name when it came from another host.
    Reply {
        key: SharedString,
        text: SharedString,
        runtime: RuntimeKind,
        from: Option<SharedString>,
        tools: Vec<ToolActivity>,
    },
    /// The reply being streamed for the active turn. `replying` is false once it stopped or
    /// failed (the partial text stays, without the in-progress tag).
    Streaming {
        text: SharedString,
        runtime: RuntimeKind,
        thinking: bool,
        replying: bool,
        tools: Vec<ToolActivity>,
    },
    /// Something went wrong with the active turn (not stored).
    Notice { text: SharedString, error: bool },
}

/// Tells the root view which conversation is open (for the sidebar selection).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatEvent {
    OpenChanged(Option<String>),
}

/// The turn this host is running, as reported by `TurnStarted` and `Chunk`s.
struct ActiveReply {
    conversation_id: String,
    user_text: String,
    /// The title the engine derived for a new chat from this prompt.
    title: String,
    runtime: RuntimeKind,
    text: String,
    thinking: bool,
    /// Turn IDs already stored when the turn started; a new turn from this host that is not in
    /// here is this turn, committed.
    baseline: HashSet<String>,
    /// Set by `TurnFailed`: why the reply ended without being stored.
    failure: Option<(String, bool)>,
    scheduled: bool,
    tools: Vec<ToolActivity>,
}

pub struct ChatView {
    commands: UnboundedSender<Command>,
    store: Arc<Store>,
    snapshot: HostSnapshot,
    open: Option<String>,
    title: SharedString,
    turns: Vec<TurnRow>,
    active: Option<ActiveReply>,
    /// I sent a prompt with no conversation open; the next `TurnStarted` opens its conversation.
    awaiting_new: bool,
    /// A prompt I sent that the engine has not answered with `TurnFinished` or `TurnFailed` yet.
    /// Holds further sends until then (the `Busy` snapshot may arrive after a second Enter).
    sending: bool,
    /// A prompt the engine refused before it started (not tied to a reply).
    notice: Option<String>,
    load_error: Option<String>,
    closing: bool,
    /// The engine's event stream ended ([`Self::engine_stopped`]): nothing answers any more, so
    /// the last snapshot (which may still say `Busy`) no longer describes EVY.
    engine_gone: bool,
    /// Whether the debug panel is open (the header toggle shows it).
    debug_open: bool,
    rows: Vec<Row>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    pub fn new(
        commands: UnboundedSender<Command>,
        store: Arc<Store>,
        snapshot: HostSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lines = settings().composer;
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(lines.min_lines, lines.max_lines)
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
            commands,
            store,
            snapshot,
            open: None,
            title: "New chat".into(),
            turns: Vec::new(),
            active: None,
            awaiting_new: false,
            sending: false,
            notice: None,
            load_error: None,
            closing: false,
            engine_gone: false,
            debug_open: false,
            rows: Vec::new(),
            scroller,
            composer,
            _subscriptions: subscriptions,
        }
    }

    // ---- read access (tests, root view) --------------------------------------------------------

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
        self.title.clone()
    }

    /// Whether a reply is streaming in the open conversation.
    pub fn is_replying(&self) -> bool {
        self.visible_active().is_some_and(|a| a.failure.is_none())
    }

    /// Why I cannot send right now, in plain words; `None` when I can.
    pub fn disabled_reason(&self) -> Option<SharedString> {
        let s = &self.snapshot;
        if self.closing {
            return Some("EVY is closing.".into());
        }
        if self.engine_gone {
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
                if self.is_replying() {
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
                desktop().shortcut_hints.toggle_debug_panel
            )),
        };
        reason.map(Into::into)
    }

    /// One line under the title: what EVY is doing right now.
    pub fn status_line(&self) -> SharedString {
        if self.closing {
            return "Closing…".into();
        }
        if self.engine_gone {
            return "EVY closed".into();
        }
        let s = &self.snapshot;
        if let Some(switch) = &s.switch {
            let to = switch.to;
            let text = match (&switch.error, switch.step) {
                (Some(error), _) => {
                    format!("Couldn't switch to {to}: {error}. Still on {}", switch.from)
                }
                (None, SwitchStep::Prepare) => match &s.runtime.state {
                    RuntimeState::Preparing { step } => format!("Preparing {to}: {step}"),
                    _ => format!("Preparing {to}…"),
                },
                (None, SwitchStep::Drain) => {
                    format!("Switching to {to} after this reply…")
                }
                (None, SwitchStep::Start | SwitchStep::Commit) => format!("Switching to {to}…"),
                (None, SwitchStep::RollBack) => {
                    format!("Couldn't switch to {to}. Going back to {}…", switch.from)
                }
            };
            return text.into();
        }
        let runtime = s.runtime.kind;
        let text = match &s.runtime.state {
            RuntimeState::Stopped => format!("{runtime} is stopped"),
            RuntimeState::Preparing { step } => format!("Preparing {runtime}: {step}"),
            RuntimeState::Starting => format!("Starting {runtime}…"),
            RuntimeState::Ready | RuntimeState::Busy => match &s.model.state {
                ModelState::Ready | ModelState::Checking => {
                    if s.active_turn.as_ref().is_some_and(|turn| turn.scheduled) {
                        format!("Running scheduled prompt · {}", s.model.model)
                    } else if matches!(s.runtime.state, RuntimeState::Busy) {
                        format!("Replying · {}", s.model.model)
                    } else {
                        format!("Ready · {}", s.model.model)
                    }
                }
                ModelState::Starting => "Starting the local model…".into(),
                ModelState::Pulling {
                    completed: Some(done),
                    total: Some(total),
                    ..
                } if *total > 0 => format!(
                    "Downloading {}: {}%",
                    s.model.model,
                    done.saturating_mul(100) / total
                ),
                ModelState::Pulling { .. } => format!("Downloading {}…", s.model.model),
                ModelState::Failed(e) => e.clone(),
            },
            RuntimeState::Draining => "Finishing the current reply…".into(),
            RuntimeState::Failed { error } => format!("{runtime} stopped: {error}"),
        };
        text.into()
    }

    /// Colour of the status dot.
    fn status_color(&self) -> Hsla {
        let s = &self.snapshot;
        if self.closing {
            return palette().yellow;
        }
        if self.engine_gone {
            return palette().subtle_foreground;
        }
        match &s.switch {
            Some(sw) if sw.error.is_some() => return palette().red,
            // The status line says "Preparing/Switching to …": not ready, whatever the old
            // runtime's state.
            Some(_) => return palette().yellow,
            None => {}
        }
        match &s.runtime.state {
            RuntimeState::Ready => match s.model.state {
                ModelState::Failed(_) => palette().red,
                ModelState::Ready | ModelState::Checking => palette().green,
                _ => palette().yellow,
            },
            RuntimeState::Busy => palette().accent,
            RuntimeState::Failed { .. } => palette().red,
            RuntimeState::Stopped => palette().subtle_foreground,
            _ => palette().yellow,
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

    /// The conversation EVY is replying in when that reply is not on screen (it may not be stored
    /// yet, so the sidebar cannot open it).
    pub fn hidden_reply(&self) -> Option<&str> {
        self.active
            .as_ref()
            .filter(|a| a.failure.is_none() && self.open.as_deref() != Some(&a.conversation_id))
            .map(|a| a.conversation_id.as_str())
    }

    // ---- inputs ---------------------------------------------------------------------------------

    /// A new host ID rereads the chat (which turns are mine changed). A peer rename only relabels
    /// the cached turns; peer counters and states change nothing here.
    pub fn set_snapshot(&mut self, snapshot: HostSnapshot, cx: &mut Context<Self>) {
        let host_changed = snapshot.host_id != self.snapshot.host_id;
        let names_changed = !snapshot.peers.iter().map(peer_name).eq(self
            .snapshot
            .peers
            .iter()
            .map(peer_name));
        self.snapshot = snapshot;
        if host_changed {
            self.reload(cx);
        } else if names_changed {
            self.rebuild_rows(cx);
        }
        cx.notify();
    }

    pub fn set_debug_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.debug_open = open;
        cx.notify();
    }

    pub fn set_closing(&mut self, closing: bool, cx: &mut Context<Self>) {
        self.closing = closing;
        cx.notify();
    }

    /// Open a conversation (`None` = a new chat).
    pub fn open(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.open != id;
        self.open = id;
        self.awaiting_new = false;
        self.notice = None;
        // A failed reply is not stored; it goes away once I look elsewhere.
        if self.active.as_ref().is_some_and(|a| {
            a.failure.is_some() && self.open.as_deref() != Some(&a.conversation_id)
        }) {
            self.active = None;
        }
        self.reload(cx);
        self.scroller.update(cx, |s, cx| {
            s.reset(self.rows.len(), cx);
            s.scroll_to_end(cx);
        });
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        if changed {
            cx.emit(ChatEvent::OpenChanged(self.open.clone()));
        }
        cx.notify();
    }

    pub fn apply_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::TurnStarted {
                conversation_id,
                user_text,
                runtime,
                scheduled,
                title,
            } => {
                let scheduled = *scheduled;
                let baseline = self
                    .store
                    .turn_ids(conversation_id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                self.active = Some(ActiveReply {
                    conversation_id: conversation_id.clone(),
                    user_text: user_text.clone(),
                    title: title.clone(),
                    runtime: *runtime,
                    text: String::new(),
                    thinking: false,
                    baseline,
                    failure: None,
                    scheduled,
                    tools: Vec::new(),
                });
                if !scheduled && self.awaiting_new && self.open.is_none() {
                    self.awaiting_new = false;
                    self.open = Some(conversation_id.clone());
                    cx.emit(ChatEvent::OpenChanged(self.open.clone()));
                }
                self.reload(cx);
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
                conversation_id, ..
            } => {
                self.sending = false;
                if self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.conversation_id == *conversation_id)
                {
                    self.active = None;
                }
                self.reload(cx);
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
            Event::StoreChanged => self.reload(cx),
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
            .send(Command::SendPrompt {
                conversation_id: self.open.clone(),
                text,
            })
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
        self.engine_gone = true;
        if let Some(active) = self.active.as_mut().filter(|a| a.failure.is_none()) {
            active.failure = Some(("EVY closed.".into(), false));
            self.rebuild_rows(cx);
        }
        cx.notify();
    }

    /// Open the chat EVY is replying in (see [`Self::hidden_reply`]).
    fn show_hidden_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.hidden_reply().map(str::to_string) {
            self.open(Some(id), window, cx);
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let _ = self.commands.send(Command::CancelTurn);
        cx.notify();
    }

    fn switch_runtime(&mut self, kind: RuntimeKind, cx: &mut Context<Self>) {
        if self.switcher_locked() || self.snapshot.selected_runtime == kind {
            return;
        }
        let _ = self.commands.send(Command::SwitchRuntime(kind));
        cx.notify();
    }

    fn switcher_locked(&self) -> bool {
        self.closing
            || self
                .snapshot
                .switch
                .as_ref()
                .is_some_and(|s| s.error.is_none())
    }

    // ---- model ----------------------------------------------------------------------------------

    /// Re-read the open conversation from the store and rebuild the rows.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_error = None;
        self.turns = match &self.open {
            Some(id) => self.store.turn_rows(id).unwrap_or_else(|e| {
                self.load_error = Some(format!("{e:#}"));
                Vec::new()
            }),
            None => Vec::new(),
        };
        // The active turn is committed once a new turn from this host is stored for its
        // conversation (`StoreChanged` may arrive before `TurnFinished`).
        if let Some(active) = &self.active
            && active.failure.is_none()
            && !self.snapshot.host_id.is_empty()
        {
            let stored = if self.open.as_deref() == Some(active.conversation_id.as_str()) {
                self.turns.clone()
            } else {
                self.store
                    .turn_rows(&active.conversation_id)
                    .unwrap_or_default()
            };
            if stored
                .iter()
                .any(|t| t.origin == self.snapshot.host_id && !active.baseline.contains(&t.turn.id))
            {
                self.active = None;
            }
        }
        self.title = match &self.open {
            None => "New chat".into(),
            Some(id) => match self.store.conversation(id).ok().flatten() {
                Some(row) => row.title.into(),
                None => self
                    .visible_active()
                    .map(|a| a.title.clone())
                    .unwrap_or_else(|| "New chat".into())
                    .into(),
            },
        };
        self.rebuild_rows(cx);
    }

    fn host_label(&self, origin: &str) -> Option<SharedString> {
        if origin == self.snapshot.host_id {
            return None;
        }
        let name = self
            .snapshot
            .peers
            .iter()
            .find(|p| p.id == origin)
            .and_then(|p| p.name.clone())
            .unwrap_or_else(|| short_id(origin).to_string());
        Some(name.into())
    }

    /// Two rows per stored turn, then [`Self::active_rows`].
    fn compute_rows(&self) -> Vec<Row> {
        let mut rows = Vec::with_capacity(self.turns.len() * 2 + 3);
        for t in &self.turns {
            rows.push(Row::Mine {
                key: format!("mine-{}", t.turn.id).into(),
                text: t.turn.user_text.clone().into(),
                scheduled: t.turn.scheduled.is_some(),
            });
            rows.push(Row::Reply {
                key: format!("reply-{}", t.turn.id).into(),
                text: t.turn.assistant_text.clone().into(),
                runtime: t.turn.runtime,
                from: self.host_label(&t.origin),
                tools: t.turn.tool_activity.clone(),
            });
        }
        rows.extend(self.active_rows());
        rows
    }

    /// The rows after the stored turns: the active reply of the open conversation, if any.
    fn active_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(active) = self.visible_active() {
            rows.push(Row::Mine {
                key: "mine-active".into(),
                text: active.user_text.clone().into(),
                scheduled: active.scheduled,
            });
            if !active.text.is_empty() || !active.tools.is_empty() || active.failure.is_none() {
                rows.push(Row::Streaming {
                    text: active.text.clone().into(),
                    runtime: active.runtime,
                    thinking: active.thinking,
                    replying: active.failure.is_none(),
                    tools: active.tools.clone(),
                });
            }
            if let Some((error, cancelled)) = &active.failure {
                rows.push(Row::Notice {
                    text: if *cancelled {
                        "I stopped this reply.".into()
                    } else {
                        format!("EVY couldn't finish this reply: {error}").into()
                    },
                    error: !cancelled,
                });
            }
        }
        rows
    }

    /// Recompute every row (open, store changes, turn start and end).
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let rows = self.compute_rows();
        self.replace_rows_from(0, rows, cx);
    }

    /// Recompute only the active reply's rows (a streamed chunk): the stored turns' rows, two per
    /// turn, are unchanged since the last full rebuild.
    fn rebuild_active_rows(&mut self, cx: &mut Context<Self>) {
        let start = 2 * self.turns.len();
        if self.rows.len() < start {
            // Out of step (should not happen): rebuild everything.
            return self.rebuild_rows(cx);
        }
        let tail = self.active_rows();
        self.replace_rows_from(start, tail, cx);
    }

    /// Replace the rows from `start` on with `tail` and splice only what changed into the
    /// scroller, so streaming text remeasures one row and the list keeps following the tail.
    fn replace_rows_from(&mut self, start: usize, tail: Vec<Row>, cx: &mut Context<Self>) {
        let common = start
            + self.rows[start..]
                .iter()
                .zip(&tail)
                .take_while(|(a, b)| a == b)
                .count();
        let old_len = self.rows.len();
        self.rows.truncate(start);
        self.rows.extend(tail);
        let new_len = self.rows.len();
        if common == old_len && common == new_len {
            return;
        }
        self.scroller.update(cx, |s, cx| {
            // Out of step (should not happen) or a rejected splice: rebuild the list.
            if s.item_count() != old_len || !s.splice(common..old_len, new_len - common, cx) {
                s.reset(new_len, cx);
            }
        });
        cx.notify();
    }

    // ---- rendering ------------------------------------------------------------------------------

    fn render_row(view: &WeakEntity<Self>, ix: usize, cx: &mut App) -> AnyElement {
        let Some((row, last)) = view.upgrade().and_then(|v| {
            let rows = &v.read(cx).rows;
            rows.get(ix).cloned().map(|r| (r, ix + 1 == rows.len()))
        }) else {
            return div().into_any_element();
        };
        let style = settings();
        let body = match row {
            Row::Mine {
                key,
                text,
                scheduled,
            } => h_flex()
                .w_full()
                .justify_end()
                .pt(if ix == 0 {
                    style.messages.first_padding_top
                } else {
                    style.messages.exchange_padding_top
                })
                .child(
                    v_flex()
                        .id(SharedString::from(format!("transcript-{ix}")))
                        .test_support()
                        .block_mouse_except_scroll()
                        .max_w(relative(style.bubble.max_width_fraction))
                        .px(style.bubble.padding_x)
                        .py(style.bubble.padding_y)
                        .rounded(style.bubble.radius)
                        .bg(palette().bubble)
                        .border(theme().border_width)
                        .border_color(palette().border_strong)
                        .text_size(text_sizes().message)
                        .line_height(style.bubble.line_height)
                        .text_color(palette().foreground)
                        .when(scheduled, |el| {
                            el.child(
                                div()
                                    .text_size(text_sizes().xs)
                                    .text_color(palette().muted_foreground)
                                    .child("Scheduled prompt"),
                            )
                        })
                        .child(SelectableText::new(key, text)),
                )
                .into_any_element(),
            Row::Reply {
                key,
                text,
                runtime,
                from,
                tools,
            } => reply_column(ix, &tools)
                .child(reply_text(key, text))
                .child(reply_tag(runtime, from, false))
                .into_any_element(),
            Row::Streaming {
                text,
                runtime,
                thinking,
                replying,
                tools,
            } => reply_column(ix, &tools)
                .when(text.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(text_sizes().message)
                            .text_color(palette().muted_foreground)
                            .child(if thinking { "Thinking…" } else { "…" }),
                    )
                })
                .when(!text.is_empty(), |el| {
                    el.child(reply_text("reply-streaming".into(), text))
                })
                .child(reply_tag(runtime, None, replying))
                .into_any_element(),
            Row::Notice { text, error } => div()
                .id(SharedString::from(format!("transcript-{ix}")))
                .test_support()
                .block_mouse_except_scroll()
                .w_full()
                .pt(space().lg)
                .text_size(text_sizes().xs)
                .text_color(if error {
                    palette().red
                } else {
                    palette().muted_foreground
                })
                .child(text)
                .into_any_element(),
        };
        // Centre a readable column inside the full-width list.
        h_flex()
            .w_full()
            .justify_center()
            .px(space().xxxl)
            .when(last, |el| el.pb(space().xxxl))
            .child(div().w_full().max_w(content_max_width()).child(body))
            .into_any_element()
    }

    fn render_missed_schedule(&self) -> Option<impl IntoElement> {
        let missed = &self.snapshot.missed_schedules;
        let group = missed
            .iter()
            .find(|group| self.open.as_deref() == Some(group.conversation_id.as_str()))
            .or_else(|| missed.first())?;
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
                    let _ = commands.send(Command::ResolveMissed {
                        version: version.clone(),
                        run,
                    });
                })
        };
        Some(
            v_flex()
                .mx(space().xxxl)
                .my(space().md)
                .p(space().lg)
                .rounded(settings().missed_schedule.radius)
                .bg(palette().panel)
                .border(theme().border_width)
                .border_color(palette().border)
                .gap(space().md)
                .text_size(text_sizes().sm)
                .child(message)
                .child(
                    div()
                        .truncate()
                        .text_color(palette().muted_foreground)
                        .child(group.prompt.clone()),
                )
                .child(
                    h_flex()
                        .gap(space().md)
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

    /// Which runtime the switcher paints as current. During a rollback that has not
    /// published its error yet, that is the one EVY is going back to.
    fn switcher_shown(&self) -> RuntimeKind {
        match self.snapshot.switch.as_ref() {
            Some(switch) if switch.error.is_none() && switch.step == SwitchStep::RollBack => {
                switch.from
            }
            Some(switch) if switch.error.is_none() => switch.to,
            _ => self.snapshot.selected_runtime,
        }
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.switcher_shown();
        let locked = self.switcher_locked();
        let style = settings().switcher;
        h_flex()
            .id("runtime-switcher")
            .block_mouse_except_scroll()
            .p(style.padding)
            .gap(style.gap)
            .rounded(style.radius)
            .bg(palette().panel)
            .border(theme().border_width)
            .border_color(palette().border_strong)
            .children(RuntimeKind::ALL.into_iter().map(|kind| {
                let selected = kind == shown;
                div()
                    .id(SharedString::from(format!("runtime-{}", kind.as_str())))
                    .px(style.segment.padding_x)
                    .h(style.segment.height)
                    .flex()
                    .items_center()
                    .rounded(style.segment.radius)
                    .text_size(text_sizes().xs)
                    .font_weight(FontWeight::MEDIUM)
                    .when(selected, |el| {
                        el.bg(palette().selected).text_color(palette().foreground)
                    })
                    .when(!selected, |el| {
                        el.text_color(palette().muted_foreground)
                            .when(!locked, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.text_color(palette().secondary_foreground))
                            })
                    })
                    .aria_selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.switch_runtime(kind, cx)))
                    .child(kind.display_name())
                    .test_support()
            }))
    }

    fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = settings();
        h_flex()
            .id("chat-header")
            .test_support()
            .titlebar_strip(window, cx)
            .px(space().xl)
            .gap(space().lg)
            .border_b(theme().border_width)
            .border_color(palette().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(style.header.title_gap)
                    .child(
                        div()
                            .truncate()
                            .text_size(text_sizes().sm)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette().foreground)
                            .child(self.title.clone()),
                    )
                    .child(
                        h_flex()
                            .id("status-line")
                            .gap(style.header.status_gap)
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .size(theme().status_dot)
                                    .rounded_full()
                                    .bg(self.status_color()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(text_sizes().xs)
                                    .text_color(palette().muted_foreground)
                                    .child(self.status_line()),
                            ),
                    ),
            )
            .child(self.render_switcher(cx))
            .child(
                div()
                    .id("toggle-debug")
                    .block_mouse_except_scroll()
                    .px(style.debug_toggle.padding_x)
                    .h(style.debug_toggle.height)
                    .flex()
                    .items_center()
                    .rounded(style.debug_toggle.radius)
                    .border(theme().border_width)
                    .border_color(palette().border_strong)
                    .text_size(text_sizes().xs)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(self.debug_open, |el| {
                        el.bg(palette().selected).text_color(palette().foreground)
                    })
                    .when(!self.debug_open, |el| {
                        el.bg(palette().panel)
                            .text_color(palette().muted_foreground)
                            .hover(|s| s.text_color(palette().secondary_foreground))
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleDebugPanel), cx)
                    })
                    .child(format!(
                        "Debug {}",
                        desktop().shortcut_hints.toggle_debug_panel
                    ))
                    .test_support(),
            )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let reason = self.disabled_reason();
        let replying = self.is_replying();
        let empty = self.composer.read(cx).value().trim().is_empty();
        let hint: SharedString = match (&self.notice, &reason) {
            (Some(n), _) => format!("EVY couldn't send that: {n}").into(),
            (None, Some(r)) => r.clone(),
            (None, None) => "Enter to send · Shift+Enter for a new line".into(),
        };
        let hint_color = if self.notice.is_some() {
            palette().red
        } else if reason.is_some() {
            palette().yellow
        } else {
            palette().subtle_foreground
        };
        let action = if replying {
            Button::new("stop")
                .small()
                .label("Stop")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else if self.hidden_reply().is_some() {
            // Stop lives with the reply; this takes me there.
            Button::new("show-reply")
                .small()
                .label("Show reply")
                .on_click(cx.listener(|this, _, window, cx| this.show_hidden_reply(window, cx)))
        } else {
            Button::new("send")
                .primary()
                .small()
                .label("Send")
                .disabled(reason.is_some() || empty)
                .on_click(cx.listener(|this, _, window, cx| this.send_from_composer(window, cx)))
        };
        h_flex()
            .id("composer-pad")
            .test_support()
            .fit_on_double_click()
            .w_full()
            .flex_none()
            .justify_center()
            .px(space().xxxl)
            .pb(space().xxl)
            .pt(space().md)
            .child(
                v_flex()
                    .w_full()
                    .max_w(content_max_width())
                    .gap(space().md)
                    .child(
                        v_flex()
                            .id("composer")
                            .test_support()
                            .block_mouse_except_scroll()
                            .w_full()
                            .rounded(settings().composer.radius)
                            .border(theme().border_width)
                            .border_color(palette().border_strong)
                            .bg(palette().panel)
                            .px(space().xs)
                            .pt(space().xs)
                            .pb(space().md)
                            .child(
                                Textarea::new(&self.composer)
                                    .appearance(false)
                                    .text_size(text_sizes().message)
                                    .aria_label("Message EVY"),
                            )
                            .child(
                                h_flex()
                                    .pl(settings().composer.hint_padding_left)
                                    .pr(settings().composer.hint_padding_right)
                                    .gap(space().lg)
                                    .child(
                                        div()
                                            .id("composer-hint")
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(text_sizes().xs)
                                            .text_color(hint_color)
                                            .child(hint),
                                    )
                                    .child(action),
                            ),
                    ),
            )
    }

    fn render_empty_state(&self) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(space().md)
            .child(
                div()
                    .id("empty-title")
                    .test_support()
                    .block_mouse_except_scroll()
                    .text_size(settings().empty_state.title_size)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette().foreground)
                    .child("Ask EVY anything."),
            )
            .child(
                div()
                    .block_mouse_except_scroll()
                    .text_size(text_sizes().sm)
                    .text_color(palette().muted_foreground)
                    .child("Replies come from a model running on this Mac."),
            )
    }
}

/// What a peer's "from …" tag depends on.
fn peer_name(p: &PeerStatus) -> (&str, Option<&str>) {
    (&p.id, p.name.as_deref())
}

fn reply_text(key: SharedString, text: SharedString) -> impl IntoElement {
    div()
        .w_full()
        .text_size(text_sizes().message)
        .line_height(settings().reply.line_height)
        .text_color(palette().foreground)
        .child(TextView::markdown(key, text).selectable(true))
}

fn reply_tag(
    runtime: RuntimeKind,
    from: Option<SharedString>,
    streaming: bool,
) -> impl IntoElement {
    let tag = settings().reply.tag;
    let pill = |text: SharedString| {
        div()
            .px(tag.padding_x)
            .py(tag.padding_y)
            .rounded(tag.radius)
            .bg(palette().elevated)
            .border(theme().border_width)
            .border_color(palette().border)
            .text_color(palette().muted_foreground)
            .child(text)
    };
    h_flex()
        .gap(space().sm)
        .text_size(tag.text_size)
        .child(pill(runtime.display_name().into()))
        .when_some(from, |el, from| {
            el.child(pill(format!("from {from}").into()))
        })
        .when(streaming, |el| {
            el.child(
                div()
                    .text_color(palette().subtle_foreground)
                    .child("replying…"),
            )
        })
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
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
                        .p(space().xl)
                        .block_mouse_except_scroll()
                        .text_size(text_sizes().xs)
                        .text_color(palette().red)
                        .child(format!("I couldn't load this chat: {e}")),
                )
            })
            .when(!empty, |el| {
                el.child(
                    MessageScroller::new("messages", self.scroller.clone(), move |ix, _, cx| {
                        Self::render_row(&weak, ix, cx)
                    })
                    // Rows space themselves (a new exchange gets more room than a reply).
                    .with_row_style({
                        let padding = settings().messages.row_padding;
                        StyleRefinement::default().pt(padding).pb(padding)
                    })
                    .with_bottom_fade(palette().background)
                    .size_full(),
                )
            });
        v_flex()
            .id("chat")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette().background)
            .child(self.render_header(window, cx))
            .children(self.render_missed_schedule())
            .child(messages)
            .child(self.render_composer(cx))
    }
}

fn reply_column(ix: usize, tools: &[ToolActivity]) -> impl IntoElement + ParentElement {
    v_flex()
        .id(SharedString::from(format!("transcript-{ix}")))
        .test_support()
        .block_mouse_except_scroll()
        .w_full()
        .pt(settings().reply.padding_top)
        .gap(settings().reply.gap)
        .children(tools.iter().map(tool_status))
}

fn tool_status(activity: &ToolActivity) -> impl IntoElement {
    let name = activity.title.as_deref().unwrap_or("Tool");
    let status = match activity.status.as_deref() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        Some("pending") => "queued",
        _ => "running",
    };
    div()
        .text_size(text_sizes().xs)
        .text_color(palette().muted_foreground)
        .child(format!("{name} · {status}"))
}
