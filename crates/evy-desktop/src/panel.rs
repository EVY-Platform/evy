//! What the panels at the window's right edge, debug and Tools, have in common.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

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

/// A section of the Tools panel, or one tool's part of it, above the line that ends it.
pub(crate) fn section<Id: Into<SharedString>>(
    id: Id,
    ui: &'static DesktopSettings,
) -> impl IntoElement + ParentElement + use<Id> {
    let t = &ui.theme;
    v_flex()
        .id(id.into())
        .test_support()
        .px(t.spacing.xl)
        .py(t.spacing.lg)
        .gap(t.spacing.xs)
        .line_height(t.line_heights.small)
        .border_b(t.border_width)
        .border_color(t.palette.border)
}

/// The name of a [`section`].
pub(crate) fn section_title<Id: Into<SharedString>>(
    id: Id,
    title: &str,
    ui: &'static DesktopSettings,
) -> impl IntoElement + Styled + use<Id> {
    let t = &ui.theme;
    line(id, title, t.palette.foreground)
        .text_size(t.text.normal)
        .font_weight(FontWeight::MEDIUM)
}

/// The row of a [`section`]'s buttons.
pub(crate) fn section_buttons(ui: &'static DesktopSettings) -> Div {
    let t = &ui.theme;
    h_flex().pt(t.spacing.xs).gap(t.spacing.md)
}

/// Asks me to confirm that `what` is removed, in place of the buttons it had. The first button is
/// under the pointer that pressed Remove.
pub(crate) fn confirm_remove_row<V: 'static>(
    what: &str,
    ui: &'static DesktopSettings,
    cx: &Context<V>,
    confirm: fn(&mut V, &mut Context<V>),
    cancel: fn(&mut V, &mut Context<V>),
) -> AnyElement {
    let texts = &ui.tools_panel.actions;
    let id = |action: &str| SharedString::from(format!("{action}-remove-{what}"));
    let confirm = Button::new(id("confirm"))
        .small()
        .label(texts.confirm_remove.as_str())
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            // The second click of a double-click on Remove, which this button replaces, confirms
            // nothing.
            if event.click_count() <= 1 {
                confirm(this, cx);
            }
        }));
    let cancel = Button::new(id("cancel"))
        .small()
        .ghost()
        .label(texts.cancel.as_str())
        .on_click(cx.listener(move |this, _, _, cx| cancel(this, cx)));
    (section_buttons(ui).child(confirm).child(cancel)).into_any_element()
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
