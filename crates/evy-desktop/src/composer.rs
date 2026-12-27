//! The box where I type and the empty chat above it. The start view and the chat both draw them, so
//! the window looks the same before and after EVY has started, except that only an EVY that has
//! started says where its model is.

use evy_host::api::HostSnapshot;
use gpui::{
    AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    button::Button,
    h_flex,
    input::{Textarea, TextareaState},
    v_flex,
};

use crate::chrome::WindowChrome as _;
use crate::panel::line;
use crate::settings::DesktopSettings;

pub(crate) fn content_max_width(settings: &DesktopSettings) -> Pixels {
    px(settings.layout.content_max_width)
}

/// An empty box, with the focus.
pub(crate) fn input<V: 'static>(
    settings: &DesktopSettings,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<TextareaState> {
    let lines = settings.chat.composer_lines;
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(lines.min, lines.max)
            .submit_on_enter(true)
            .placeholder("Message EVY")
    });
    input.update(cx, |state, cx| state.focus(window, cx));
    input
}

/// Puts `text` in the box `input`, with the cursor behind it, so that I can type on.
pub(crate) fn set_text<V: 'static>(
    input: &Entity<TextareaState>,
    text: String,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    input.update(cx, |state, cx| {
        let end = text.len();
        state.set_value(text, window, cx);
        state.set_selected_range(end..end, cx);
    });
}

/// The box `input` with `hint` and the `controls` under it.
pub(crate) fn frame<C: IntoIterator<Item = Button>>(
    settings: &DesktopSettings,
    input: &Entity<TextareaState>,
    hint: SharedString,
    hint_color: Hsla,
    controls: C,
) -> impl IntoElement + use<C> {
    let t = &settings.theme;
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
                            Textarea::new(input)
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
                                        .aria_label(hint.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(t.text.small)
                                        .text_color(hint_color)
                                        .child(hint),
                                )
                                .children(controls),
                        ),
                ),
        )
}

/// `host`: what says who replies, once EVY told.
pub(crate) fn empty_chat(
    settings: &DesktopSettings,
    host: Option<&HostSnapshot>,
) -> impl IntoElement + use<> {
    let replies = host.map(|host| {
        let model = &host.model;
        if let Some(other) = &host.runtime.other_model {
            format!("Replies come from {}.", other.agents.model)
        } else if let Some(claude) = &host.model_use.chat {
            format!("Replies come from {claude} at Anthropic.")
        } else if model.local {
            "Replies come from a model running on this computer.".to_owned()
        } else {
            format!("Replies come from the model at {}.", model.endpoint)
        }
    });
    let t = &settings.theme;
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
                .text_size(settings.chat.empty_title_size)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.palette.foreground)
                .child("Ask EVY anything."),
        )
        .children(replies.map(|replies| {
            div()
                .block_mouse_except_scroll()
                .text_size(t.text.normal)
                .child(line("empty-replies", &replies, t.palette.muted_foreground))
        }))
}
