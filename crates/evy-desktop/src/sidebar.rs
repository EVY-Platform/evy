//! Sidebar: "New chat" and the conversation list (title, relative time), reloaded from the
//! store on `StoreChanged`. The root view sets the width.

use std::sync::Arc;

use evy_host::record::now_ms;
use evy_host::store::{ConversationRow, Store};
use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};

use crate::chrome::WindowChrome as _;
use crate::format::relative_time;
use crate::settings::desktop;
use crate::theme::{palette, space, text_sizes, theme};

/// What the sidebar asks the root view to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    NewChat,
    Open(String),
}

pub struct Sidebar {
    store: Arc<Store>,
    host_name: SharedString,
    conversations: Vec<ConversationRow>,
    selected: Option<String>,
    load_error: Option<String>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(store: Arc<Store>, host_name: impl Into<SharedString>) -> Self {
        let mut sidebar = Sidebar {
            store,
            host_name: host_name.into(),
            conversations: Vec::new(),
            selected: None,
            load_error: None,
        };
        sidebar.load();
        sidebar
    }

    pub fn conversations(&self) -> &[ConversationRow] {
        &self.conversations
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    fn load(&mut self) {
        match self.store.conversations() {
            Ok(rows) => {
                self.conversations = rows;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(format!("{e:#}")),
        }
    }

    /// Re-read the conversation list from the store.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load();
        cx.notify();
    }

    pub fn set_selected(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.selected = id;
            cx.notify();
        }
    }

    pub fn set_host_name(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.host_name.as_ref() != name {
            self.host_name = name.to_string().into();
            cx.notify();
        }
    }

    fn render_row(
        &self,
        row: &ConversationRow,
        now: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected.as_deref() == Some(row.id.as_str());
        let id = row.id.clone();
        let style = desktop().sidebar.row;
        h_flex()
            .id(SharedString::from(format!("conversation-{}", row.id)))
            .test_support()
            .mx(space().md)
            .px(space().md)
            .h(style.height)
            .gap(space().md)
            .rounded(style.radius)
            .cursor_pointer()
            .block_mouse_except_scroll()
            .when(selected, |el| el.bg(palette().selected))
            .when(!selected, |el| el.hover(|s| s.bg(palette().elevated)))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SidebarEvent::Open(id.clone()));
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(text_sizes().sm)
                    .text_color(if selected {
                        palette().foreground
                    } else {
                        palette().secondary_foreground
                    })
                    .child(row.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(text_sizes().xs)
                    .text_color(palette().subtle_foreground)
                    .child(relative_time(row.updated_at_ms, now)),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let settings = desktop();
        let style = settings.sidebar.new_chat;
        let new_chat = h_flex()
            .id("new-chat")
            .test_support()
            .mx(space().md)
            .px(space().md)
            .h(style.height)
            .gap(space().md)
            .rounded(style.radius)
            .border(theme().border_width)
            .border_color(palette().border_strong)
            .bg(palette().elevated)
            .hover(|s| s.bg(palette().selected))
            .cursor_pointer()
            .block_mouse_except_scroll()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::NewChat)))
            .child(
                div()
                    .text_color(palette().muted_foreground)
                    .text_size(style.icon_size)
                    .child("+"),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(text_sizes().sm)
                    .font_weight(FontWeight::MEDIUM)
                    .child("New chat"),
            )
            .child(
                div()
                    .text_size(text_sizes().xs)
                    .text_color(palette().subtle_foreground)
                    .child(settings.shortcut_hints.new_chat.as_str()),
            );

        let list = v_flex()
            .id("conversation-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(space().xxs)
            .pb(space().lg)
            .child(
                div()
                    .px(space().xl)
                    .pt(space().xl)
                    .pb(space().xs)
                    .text_size(text_sizes().xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette().subtle_foreground)
                    .block_mouse_except_scroll()
                    .child("Chats"),
            )
            .when_some(self.load_error.clone(), |el, e| {
                el.child(
                    div()
                        .px(space().xl)
                        .text_size(text_sizes().xs)
                        .text_color(palette().red)
                        .block_mouse_except_scroll()
                        .child(format!("I couldn't load my chats: {e}")),
                )
            })
            .when(self.conversations.is_empty(), |el| {
                el.child(
                    div()
                        .px(space().xl)
                        .py(space().xs)
                        .text_size(text_sizes().sm)
                        .text_color(palette().subtle_foreground)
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
            .bg(palette().panel)
            .child(
                // Title-bar strip: traffic lights on the left, my host name on the right.
                h_flex()
                    .id("sidebar-titlebar")
                    .test_support()
                    .titlebar_strip(window, cx)
                    .pl(settings.sidebar.titlebar_leading_inset)
                    .pr(space().xl)
                    .justify_end()
                    .child(
                        div()
                            .id("sidebar-host")
                            .test_support()
                            .block_mouse_except_scroll()
                            .text_size(text_sizes().xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette().muted_foreground)
                            .truncate()
                            .child(format!("EVY · {}", self.host_name)),
                    ),
            )
            .child(new_chat)
            .child(list)
    }
}
