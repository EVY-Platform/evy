//! What the panels at the window's right edge, debug and Tools, have in common.

use gpui::{
    App, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;

use crate::chrome::WindowChrome as _;
use crate::format::escape_controls;
use crate::settings::{AppAction, DesktopSettings, current};

/// The panel's title and the shortcut of the action that opens and closes it.
pub(crate) fn titlebar(
    id: &'static str,
    title: &'static str,
    toggle: AppAction,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let ui = current(cx);
    let t = &ui.theme;
    h_flex()
        .id(id)
        .test_support()
        .titlebar_strip(window, cx)
        .px(t.spacing.xl)
        .justify_between()
        .border_b(t.border_width)
        .border_color(t.palette.border)
        .child(
            div()
                .block_mouse_except_scroll()
                .text_size(t.text.normal)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.palette.foreground)
                .child(title),
        )
        .child(
            div()
                .block_mouse_except_scroll()
                .text_color(t.palette.subtle_foreground)
                .children(ui.shortcut_hint(toggle)),
        )
}

/// Says that the panel's last command found no engine.
pub(crate) fn engine_gone(
    id: &'static str,
    ui: &'static DesktopSettings,
) -> impl IntoElement + use<> {
    let t = &ui.theme;
    div()
        .id(id)
        .test_support()
        .px(t.spacing.xl)
        .py(t.spacing.xs)
        .text_color(t.palette.red)
        .child(ui.side_panels.engine_gone.as_str())
}

/// A line of text. Steps and failures may hold what an installer printed.
pub(crate) fn line<Id: Into<SharedString>>(
    id: Id,
    text: &str,
    color: Hsla,
) -> impl IntoElement + Styled + use<Id> {
    let text = SharedString::from(escape_controls(text));
    div()
        .id(id.into())
        .test_support()
        .min_w_0()
        .text_color(color)
        .aria_label(text.clone())
        .child(text)
}
