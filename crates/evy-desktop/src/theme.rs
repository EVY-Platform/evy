//! Linear palette, copied from the GPUI spike and extended, applied on top of gpui-kit's theme. The
//! values live in the `theme` section of `config/desktop.json`; these are short accessors for the
//! views.

use gpui::App;
use gpui_kit::component::Theme;

use crate::settings::{Palette, Spacing, TextSizes, ThemeSettings, desktop};

pub fn theme() -> &'static ThemeSettings {
    &desktop().theme
}

pub fn palette() -> &'static Palette {
    &theme().palette
}

pub fn text_sizes() -> &'static TextSizes {
    &theme().text
}

pub fn space() -> &'static Spacing {
    &theme().spacing
}

/// Monospace face for ids, paths and the log.
pub fn mono_font() -> &'static str {
    &theme().mono_font
}

pub fn apply(cx: &mut App) {
    let settings = theme();
    let p = &settings.palette;
    Theme::change(settings.mode, None, cx);
    Theme::update(cx, |t| {
        t.colors.background = p.background;
        t.colors.foreground = p.foreground;
        t.colors.border = p.border;
        t.colors.input = p.border_strong;
        t.colors.muted = p.elevated;
        t.colors.muted_foreground = p.muted_foreground;
        t.colors.primary = p.accent;
        t.colors.primary_hover = p.accent_hover;
        t.colors.primary_active = p.accent;
        t.colors.primary_foreground = p.foreground;
        t.colors.secondary = p.elevated;
        t.colors.secondary_hover = p.selected;
        t.colors.secondary_active = p.selected;
        t.colors.secondary_foreground = p.foreground;
        t.colors.accent = p.selected;
        t.colors.accent_foreground = p.foreground;
        t.colors.list_hover = p.elevated;
        t.colors.list_active = p.selected;
        t.colors.ring = p.accent;
        t.colors.caret = p.foreground;
        t.colors.selection = settings.selection.hsla();
        t.colors.sidebar = p.panel;
        t.colors.sidebar_border = p.border;
        t.colors.popover = p.panel;
        t.colors.popover_foreground = p.foreground;
        t.colors.title_bar = p.background;
        t.colors.scrollbar = p.scrollbar_track;
        t.colors.scrollbar_thumb = p.border_strong;
        t.colors.scrollbar_thumb_hover = p.subtle_foreground;
        t.font_size = settings.font_size;
        t.radius = settings.radius;
    });
}
