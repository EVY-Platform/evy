//! Sidebar: "New chat" and the conversation list (title, relative time), reloaded from the
//! store on `StoreChanged`. The root view sets the width; empty space toggles fullscreen.

use std::sync::Arc;

use evy_host::record::now_ms;
use evy_host::store::{ConversationRow, Store};
use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};

use crate::HEADER_HEIGHT;
use crate::chrome::WindowChrome as _;
use crate::format::relative_time;
use crate::theme::{TEXT_SM, TEXT_XS, c, palette};

pub const SIDEBAR_WIDTH: f32 = 220.;
/// Narrowest sidebar that still shows "New chat" and a truncated title.
pub const MIN_SIDEBAR_WIDTH: f32 = 168.;
/// Chat column kept beside the sidebar, including while the debug panel is open.
pub const MIN_CHAT_WIDTH: f32 = 320.;
pub const SIDEBAR_DIVIDER_WIDTH: f32 = 6.;

/// Width the divider may settle on: at least [`MIN_SIDEBAR_WIDTH`], and no wider than the
/// window minus the divider, the debug panel and a usable chat column.
pub fn clamp_sidebar_width(width: f32, window_width: f32, debug_width: f32) -> f32 {
    if window_width <= 0. {
        return width.max(MIN_SIDEBAR_WIDTH);
    }
    let max = (window_width - debug_width - SIDEBAR_DIVIDER_WIDTH - MIN_CHAT_WIDTH)
        .max(MIN_SIDEBAR_WIDTH);
    width.clamp(MIN_SIDEBAR_WIDTH, max)
}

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
        h_flex()
            .id(SharedString::from(format!("conversation-{}", row.id)))
            .test_support()
            .mx_2()
            .px_2()
            .h(px(30.))
            .gap_2()
            .rounded(px(6.))
            .cursor_pointer()
            .block_mouse_except_scroll()
            .when(selected, |el| el.bg(c(palette::SELECTED)))
            .when(!selected, |el| el.hover(|s| s.bg(c(palette::ELEVATED))))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SidebarEvent::Open(id.clone()));
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(TEXT_SM))
                    .text_color(c(if selected {
                        palette::FG
                    } else {
                        palette::SECONDARY_FG
                    }))
                    .child(row.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(TEXT_XS))
                    .text_color(c(palette::SUBTLE_FG))
                    .child(relative_time(row.updated_at_ms, now)),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let new_chat = h_flex()
            .id("new-chat")
            .test_support()
            .mx_2()
            .px_2()
            .h(px(32.))
            .gap_2()
            .rounded(px(6.))
            .border_1()
            .border_color(c(palette::BORDER_STRONG))
            .bg(c(palette::ELEVATED))
            .hover(|s| s.bg(c(palette::SELECTED)))
            .cursor_pointer()
            .block_mouse_except_scroll()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::NewChat)))
            .child(
                div()
                    .text_color(c(palette::MUTED_FG))
                    .text_size(px(15.))
                    .child("+"),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(TEXT_SM))
                    .font_weight(FontWeight::MEDIUM)
                    .child("New chat"),
            )
            .child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(c(palette::SUBTLE_FG))
                    .child("⌘N"),
            );

        let list = v_flex()
            .id("conversation-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_0p5()
            .pb_3()
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_1()
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(palette::SUBTLE_FG))
                    .block_mouse_except_scroll()
                    .child("Chats"),
            )
            .when_some(self.load_error.clone(), |el, e| {
                el.child(
                    div()
                        .px_4()
                        .text_size(px(TEXT_XS))
                        .text_color(c(palette::RED))
                        .block_mouse_except_scroll()
                        .child(format!("I couldn't load my chats: {e}")),
                )
            })
            .when(self.conversations.is_empty(), |el| {
                el.child(
                    div()
                        .px_4()
                        .py_1()
                        .text_size(px(TEXT_SM))
                        .text_color(c(palette::SUBTLE_FG))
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
            .blank_fullscreen()
            .w_full()
            .h_full()
            .bg(c(palette::PANEL))
            .child(
                // Title-bar strip: traffic lights on the left, my host name on the right.
                h_flex()
                    .id("sidebar-titlebar")
                    .test_support()
                    .titlebar_strip()
                    .h(px(HEADER_HEIGHT))
                    .flex_none()
                    .pl(px(84.))
                    .pr_4()
                    .justify_end()
                    .child(
                        div()
                            .id("sidebar-host")
                            .test_support()
                            .block_mouse_except_scroll()
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(palette::MUTED_FG))
                            .truncate()
                            .child(format!("EVY · {}", self.host_name)),
                    ),
            )
            .child(new_chat)
            .child(list)
    }
}
