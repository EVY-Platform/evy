//! Sidebar: "New chat", "Tools" and the conversation list (title, relative time). The list is asked
//! of the engine when the window opens and again on `StoreChanged` and `TurnFinished`; the reply is
//! applied when it comes (see `crate::history`). A chat that is not saved yet, but where EVY replies,
//! a message waits or I left a draft, comes first. The selection is the chat view's, never taken
//! from a list reply. The root view sets the width.

use std::collections::HashSet;

use evy_host::api::{ConversationSummary, HistoryRequest, HostSnapshot};
use evy_host::fresh::now_ms;
use gpui::{
    AnyElement, Context, Div, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};
use tokio::sync::mpsc::UnboundedSender;

use crate::actions::ToggleToolsPanel;
use crate::chrome::WindowChrome as _;
use crate::format::{first_message_title, relative_time};
use crate::history::{self, Requests};
use crate::settings::{AppAction, DesktopSettings, ThemeSettings, current};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    NewChat,
    Open(String),
}

/// A chat the saved list may not have.
#[derive(Clone, Debug, PartialEq, Eq)]
struct UnsavedChat {
    id: String,
    title: String,
    state: ChatState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatState {
    Replying,
    Queued,
    /// It has only the text I left in its box.
    Draft,
    /// Its turn ended. The list being read says whether that saved the chat.
    Ended,
}

impl ChatState {
    fn label(self) -> &'static str {
        match self {
            ChatState::Replying => "replying",
            ChatState::Queued => "queued",
            ChatState::Draft => "draft",
            ChatState::Ended => "now",
        }
    }
}

#[derive(Debug)]
pub struct Sidebar {
    history: UnboundedSender<HistoryRequest>,
    host_id: String,
    host_name: SharedString,
    conversations: Vec<ConversationSummary>,
    /// Those of the snapshot.
    unsaved: Vec<UnsavedChat>,
    /// Those with a draft.
    drafts: Vec<UnsavedChat>,
    /// The chats where a message of EVY waits for my answer.
    asking: HashSet<String>,
    selected: Option<String>,
    tools_open: bool,
    load_error: Option<String>,
    /// A list has arrived (until then "No chats yet" would be a guess).
    loaded: bool,
    requests: Requests,
    /// The read in flight and its follow-ups; dropped on close.
    loading: Option<Task<()>>,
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
            unsaved: Vec::new(),
            drafts: Vec::new(),
            asking: HashSet::new(),
            selected: None,
            tools_open: false,
            load_error: None,
            loaded: false,
            requests: Requests::new(true),
            loading: None,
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

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let generation = self.requests.request();
        self.dispatch(generation, cx);
    }

    fn dispatch(&mut self, generation: Option<u64>, cx: &mut Context<Self>) {
        let Some(generation) = generation else {
            return;
        };
        let history = self.history.clone();
        self.loading = Some(history::spawn_reads(
            cx,
            generation,
            move |_| history::list(&history),
            Self::apply,
        ));
    }

    fn apply(
        &mut self,
        generation: u64,
        reply: Result<Vec<ConversationSummary>, String>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let done = self.requests.complete(generation);
        if done.current {
            match reply {
                Ok(rows) => {
                    self.conversations = rows;
                    self.load_error = None;
                    self.loaded = true;
                    // With a follow-up, this read may be from before a turn ended.
                    if done.follow_up.is_none() {
                        self.unsaved.retain(|chat| chat.state != ChatState::Ended);
                    }
                }
                // The rows I had stay; the error says they may be stale.
                Err(e) => self.load_error = Some(e),
            }
            cx.notify();
        }
        done.follow_up
    }

    pub fn set_closing(&mut self, cx: &mut Context<Self>) {
        self.requests.close();
        self.loading = None;
        cx.notify();
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            cx.notify();
        }
    }

    pub fn set_tools_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.tools_open = open;
        cx.notify();
    }

    /// Takes the chats of the running turn and of the waiting messages from `snapshot`. A chat whose
    /// turn ended stays until a list read after that says whether it is saved.
    pub fn set_unsaved(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        let running = (snapshot.active_turn.iter())
            .map(|turn| (&turn.conversation_id, &turn.user_text, ChatState::Replying));
        let waiting = (snapshot.waiting.iter())
            .map(|prompt| (&prompt.conversation_id, &prompt.text, ChatState::Queued));
        let mut chats: Vec<UnsavedChat> = Vec::new();
        for (id, text, state) in running.chain(waiting) {
            if !chats.iter().any(|chat| chat.id == *id) {
                chats.push(UnsavedChat {
                    id: id.clone(),
                    title: first_message_title(text),
                    state,
                });
            }
        }
        let ended = (self.unsaved.iter())
            .filter(|old| old.state != ChatState::Queued)
            .filter(|old| !chats.iter().any(|chat| chat.id == old.id) && !self.is_saved(&old.id));
        let ended: Vec<UnsavedChat> = ended.cloned().collect();
        let ended_now = ended.iter().any(|old| old.state == ChatState::Replying);
        chats.extend(ended.into_iter().map(|old| UnsavedChat {
            state: ChatState::Ended,
            ..old
        }));
        if self.unsaved == chats {
            return;
        }
        self.unsaved = chats;
        if ended_now {
            self.reload(cx);
        }
        cx.notify();
    }

    /// Takes the chats with a draft, and what each draft says.
    pub fn set_drafts(&mut self, chats: Vec<(String, String)>, cx: &mut Context<Self>) {
        let drafts = chats.into_iter().map(|(id, text)| UnsavedChat {
            id,
            title: first_message_title(&text),
            state: ChatState::Draft,
        });
        let drafts: Vec<UnsavedChat> = drafts.collect();
        if self.drafts != drafts {
            self.drafts = drafts;
            cx.notify();
        }
    }

    pub fn set_asking(&mut self, snapshot: &HostSnapshot, cx: &mut Context<Self>) {
        let asking: HashSet<String> = (snapshot.messages.iter())
            .filter(|message| message.asks())
            .map(|message| message.conversation_id.clone())
            .collect();
        if self.asking != asking {
            self.asking = asking;
            cx.notify();
        }
    }

    /// The unsaved chats to show above the saved list.
    fn unsaved_chats(&self) -> impl Iterator<Item = &UnsavedChat> {
        // Until the list arrives, any of these chats may be a saved one.
        let known = |draft: &&UnsavedChat| self.unsaved.iter().any(|chat| chat.id == draft.id);
        let drafts = self.drafts.iter().filter(move |draft| !known(draft));
        (self.unsaved.iter().chain(drafts))
            .filter(|_| self.loaded)
            .filter(|chat| !self.is_saved(&chat.id))
    }

    fn is_saved(&self, id: &str) -> bool {
        self.conversations.iter().any(|chat| chat.id == id)
    }

    pub fn set_host(&mut self, host_id: &str, name: &str, cx: &mut Context<Self>) {
        if self.host_name.as_ref() != name {
            self.host_name = name.to_string().into();
            cx.notify();
        }
        if self.host_id != host_id {
            host_id.clone_into(&mut self.host_id);
            let generation = self.requests.retarget(true);
            self.dispatch(generation, cx);
        }
    }

    fn render_row(
        &self,
        id: &str,
        title: String,
        when: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let selected = self.selected.as_deref() == Some(id);
        let row_id = SharedString::from(format!("conversation-{id}"));
        let asks = (self.asking.contains(id)).then(|| SharedString::from(format!("asks-{id}")));
        let id = id.to_owned();
        let t = &current(cx).theme;
        h_flex()
            .id(row_id)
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
                    .child(title),
            )
            .children(asks.map(|id| {
                div()
                    .id(id)
                    .test_support()
                    .flex_none()
                    .text_size(t.text.small)
                    .text_color(t.palette.yellow)
                    .child("asks me")
            }))
            .child(
                div()
                    .flex_none()
                    .text_size(t.text.small)
                    .text_color(t.palette.subtle_foreground)
                    .child(when),
            )
    }

    /// Opens and closes the Tools panel, and is painted as selected while it is open.
    fn render_tools_toggle(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let settings = current(cx);
        let t = &settings.theme;
        action_row("toggle-tools", t)
            .mt(t.spacing.xs)
            .text_size(t.text.normal)
            .text_color(t.palette.secondary_foreground)
            .when(self.tools_open, |el| {
                el.bg(t.palette.selected).text_color(t.palette.foreground)
            })
            .when(!self.tools_open, |el| {
                el.hover(|s| s.bg(t.palette.elevated))
            })
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleToolsPanel), cx))
            .child(div().flex_1().child(settings.tools_panel.title.as_str()))
            .child(shortcut(AppAction::ToggleToolsPanel, settings))
    }
}

/// The frame of a row of the sidebar that does something.
fn action_row(
    id: &'static str,
    t: &ThemeSettings,
) -> impl StatefulInteractiveElement + Styled + ParentElement + IntoElement + use<> {
    h_flex()
        .id(id)
        .test_support()
        .mx(t.spacing.md)
        .px(t.spacing.md)
        .h(t.control.height)
        .gap(t.spacing.md)
        .rounded(t.radii.medium)
        .cursor_pointer()
        .block_mouse_except_scroll()
}

/// The keys for `action`, at the end of its row.
fn shortcut(action: AppAction, settings: &DesktopSettings) -> Div {
    let t = &settings.theme;
    div()
        .text_size(t.text.small)
        .text_color(t.palette.subtle_foreground)
        .children(settings.shortcut_hint(action))
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let settings = current(cx);
        let t = &settings.theme;
        let new_chat = action_row("new-chat", t)
            .border(t.border_width)
            .border_color(t.palette.border_strong)
            .bg(t.palette.elevated)
            .hover(|s| s.bg(t.palette.selected))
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
            .child(shortcut(AppAction::NewChat, settings));

        let unsaved = self.unsaved_chats().map(|chat| {
            let when = chat.state.label().to_owned();
            self.render_row(&chat.id, chat.title.clone(), when, cx)
                .into_any_element()
        });
        let mut rows: Vec<AnyElement> = unsaved.collect();
        rows.extend(self.conversations.iter().map(|chat| {
            let when = relative_time(chat.updated_at_ms, now);
            self.render_row(&chat.id, chat.title.clone(), when, cx)
                .into_any_element()
        }));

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
            .when(self.loaded && rows.is_empty(), |el| {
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
            .children(rows);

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
            .child(self.render_tools_toggle(cx))
            .child(list)
    }
}
