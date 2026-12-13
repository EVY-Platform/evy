//! Sidebar: "New chat" and the conversation list (title, relative time). The list is asked of the
//! engine when the window opens and again on `StoreChanged` and `TurnFinished`; the reply is
//! applied when it comes (see [`crate::history`]). The selection is the chat view's, never taken
//! from a list reply. The root view sets the width.

use evy_host::api::{ConversationSummary, HistoryRequest};
use evy_host::record::now_ms;
use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};
use tokio::sync::mpsc::UnboundedSender;

use crate::chrome::WindowChrome as _;
use crate::format::relative_time;
use crate::history::{self, Requests};
use crate::settings::{AppAction, current};

/// What the sidebar asks the root view to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    NewChat,
    Open(String),
}

pub struct Sidebar {
    history: UnboundedSender<HistoryRequest>,
    host_id: String,
    host_name: SharedString,
    conversations: Vec<ConversationSummary>,
    selected: Option<String>,
    load_error: Option<String>,
    /// A list has arrived (until then "No chats yet" would be a guess).
    loaded: bool,
    requests: Requests,
    /// The read in flight and its follow-ups; dropped on close.
    loading: Option<Task<()>>,
    closing: bool,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    /// Asks for the list at once, whatever the runtime is doing.
    pub fn new(
        history: UnboundedSender<HistoryRequest>,
        host_id: impl Into<String>,
        host_name: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut sidebar = Sidebar {
            history,
            host_id: host_id.into(),
            host_name: host_name.into(),
            conversations: Vec::new(),
            selected: None,
            load_error: None,
            loaded: false,
            requests: Requests::default(),
            loading: None,
            closing: false,
        };
        sidebar.reload(cx);
        sidebar
    }

    pub fn conversations(&self) -> &[ConversationSummary] {
        &self.conversations
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Ask the engine for the list again (one read in flight at most; see [`Requests`]).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if let Some(generation) = self.requests.request() {
            self.dispatch(generation, cx);
        }
    }

    /// Await the reply off the event pump, apply it, and serve the follow-up it asks for.
    fn dispatch(&mut self, generation: u64, cx: &mut Context<Self>) {
        let history = self.history.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let mut generation = generation;
            loop {
                let reply = history::list(&history).await;
                let next = this.update(cx, |this, cx| this.apply(generation, reply, cx));
                match next {
                    Ok(Some(follow_up)) => generation = follow_up,
                    _ => return,
                }
            }
        }));
    }

    fn apply(
        &mut self,
        generation: u64,
        reply: Result<Vec<ConversationSummary>, String>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if self.closing {
            return None;
        }
        let done = self.requests.complete(generation);
        if done.current {
            match reply {
                Ok(rows) => {
                    self.conversations = rows;
                    self.load_error = None;
                    self.loaded = true;
                }
                // The rows I had stay; the error says they may be stale.
                Err(e) => self.load_error = Some(e),
            }
            cx.notify();
        }
        done.follow_up
    }

    /// Quitting: stop waiting for replies and ignore any that still come.
    pub fn set_closing(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        self.loading = None;
        cx.notify();
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            cx.notify();
        }
    }

    /// The host's name and id from the snapshot. Another host id is another list: earlier replies
    /// are stale and the list is asked for again.
    pub fn set_host(&mut self, host_id: &str, name: &str, cx: &mut Context<Self>) {
        if self.host_name.as_ref() != name {
            self.host_name = name.to_string().into();
            cx.notify();
        }
        if self.host_id != host_id {
            self.host_id = host_id.to_owned();
            if !self.closing
                && let Some(generation) = self.requests.retarget(true)
            {
                self.dispatch(generation, cx);
            }
        }
    }

    fn render_row(
        &self,
        row: &ConversationSummary,
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected.as_deref() == Some(row.id.as_str());
        let id = row.id.clone();
        let t = &current(cx).theme;
        h_flex()
            .id(SharedString::from(format!("conversation-{}", row.id)))
            .test_support()
            .mx(t.spacing.md)
            .px(t.spacing.md)
            .h(t.control.height)
            .gap(t.spacing.md)
            .rounded(t.radii.medium)
            .cursor_pointer()
            .block_mouse_except_scroll()
            .when(selected, |el| el.bg(t.palette.selected))
            .when(!selected, |el| el.hover(|s| s.bg(t.palette.elevated)))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SidebarEvent::Open(id.clone()));
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(t.text.normal)
                    .text_color(if selected {
                        t.palette.foreground
                    } else {
                        t.palette.secondary_foreground
                    })
                    .child(row.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(t.text.small)
                    .text_color(t.palette.subtle_foreground)
                    .child(relative_time(row.updated_at_ms, now)),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let settings = current(cx);
        let t = &settings.theme;
        let new_chat = h_flex()
            .id("new-chat")
            .test_support()
            .mx(t.spacing.md)
            .px(t.spacing.md)
            .h(t.control.height)
            .gap(t.spacing.md)
            .rounded(t.radii.medium)
            .border(t.border_width)
            .border_color(t.palette.border_strong)
            .bg(t.palette.elevated)
            .hover(|s| s.bg(t.palette.selected))
            .cursor_pointer()
            .block_mouse_except_scroll()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::NewChat)))
            .child(
                div()
                    .text_color(t.palette.muted_foreground)
                    .text_size(settings.sidebar.new_chat_icon_size)
                    .child("+"),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(t.text.normal)
                    .font_weight(FontWeight::MEDIUM)
                    .child("New chat"),
            )
            .child(
                div()
                    .text_size(t.text.small)
                    .text_color(t.palette.subtle_foreground)
                    .children(settings.shortcut_hint(AppAction::NewChat)),
            );

        let list = v_flex()
            .id("conversation-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(t.spacing.xxs)
            .pb(t.spacing.lg)
            .child(
                div()
                    .px(t.spacing.xl)
                    .pt(t.spacing.xl)
                    .pb(t.spacing.xs)
                    .text_size(t.text.small)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.palette.subtle_foreground)
                    .block_mouse_except_scroll()
                    .child("Chats"),
            )
            .when_some(self.load_error.clone(), |el, e| {
                el.child(
                    div()
                        .px(t.spacing.xl)
                        .text_size(t.text.small)
                        .text_color(t.palette.red)
                        .block_mouse_except_scroll()
                        .child(e),
                )
            })
            .when(self.loaded && self.conversations.is_empty(), |el| {
                el.child(
                    div()
                        .px(t.spacing.xl)
                        .py(t.spacing.xs)
                        .text_size(t.text.normal)
                        .text_color(t.palette.subtle_foreground)
                        .block_mouse_except_scroll()
                        .child("No chats yet"),
                )
            })
            .children(
                self.conversations
                    .clone()
                    .iter()
                    .map(|row| self.render_row(row, now, cx).into_any_element()),
            );

        v_flex()
            .id("sidebar")
            .test_support()
            .fit_on_double_click()
            .w_full()
            .h_full()
            .bg(t.palette.panel)
            .child(
                // Title-bar strip: traffic lights on the left, my host name on the right.
                h_flex()
                    .id("sidebar-titlebar")
                    .test_support()
                    .titlebar_strip(window, cx)
                    .pl(settings.sidebar.titlebar_leading_inset)
                    .pr(t.spacing.xl)
                    .justify_end()
                    .child(
                        div()
                            .id("sidebar-host")
                            .test_support()
                            .block_mouse_except_scroll()
                            .text_size(t.text.small)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.palette.muted_foreground)
                            .truncate()
                            .child(format!("EVY · {}", self.host_name)),
                    ),
            )
            .child(new_chat)
            .child(list)
    }
}
