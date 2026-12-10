//! Linear palette, copied from the GPUI spike and extended. Applied on top of gpui-kit's dark
//! theme.

use gpui::{App, Hsla, px, rgb};
use gpui_kit::component::{Theme, ThemeMode};

pub mod palette {
    pub const BG: u32 = 0x0f1011; // window background (chat)
    pub const PANEL: u32 = 0x141516; // sidebar, debug panel, composer
    pub const ELEVATED: u32 = 0x1c1d21; // hover, inputs, selected rows
    pub const SELECTED: u32 = 0x222328; // selected sidebar row, active segment
    pub const BUBBLE: u32 = 0x23252b; // my messages
    pub const BORDER: u32 = 0x23252a;
    pub const BORDER_STRONG: u32 = 0x2e3036;
    pub const FG: u32 = 0xf7f8f8;
    pub const SECONDARY_FG: u32 = 0xd0d6e0;
    pub const MUTED_FG: u32 = 0x8a8f98;
    pub const SUBTLE_FG: u32 = 0x62666d;
    pub const ACCENT: u32 = 0x5e6ad2; // Linear indigo
    pub const ACCENT_HOVER: u32 = 0x6e79d6;
    pub const GREEN: u32 = 0x4cb782;
    pub const YELLOW: u32 = 0xe2b340;
    pub const RED: u32 = 0xeb5757;
}

/// Explicit text sizes. The theme's rem is its 13 px font size, so GPUI's `text_xs()` would be
/// under 10 px; the views use these instead.
pub const TEXT_XS: f32 = 12.;
pub const TEXT_SM: f32 = 13.;
/// Message text in the chat.
pub const TEXT_MESSAGE: f32 = 14.;
/// Monospace values in the debug panel and the log.
pub const TEXT_MONO: f32 = 11.5;

/// Monospace face for ids, paths and the log.
pub const MONO_FONT: &str = "Menlo";

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn apply(cx: &mut App) {
    use palette::*;
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        t.colors.background = c(BG);
        t.colors.foreground = c(FG);
        t.colors.border = c(BORDER);
        t.colors.input = c(BORDER_STRONG);
        t.colors.muted = c(ELEVATED);
        t.colors.muted_foreground = c(MUTED_FG);
        t.colors.primary = c(ACCENT);
        t.colors.primary_hover = c(ACCENT_HOVER);
        t.colors.primary_active = c(ACCENT);
        t.colors.primary_foreground = c(FG);
        t.colors.secondary = c(ELEVATED);
        t.colors.secondary_hover = c(SELECTED);
        t.colors.secondary_active = c(SELECTED);
        t.colors.secondary_foreground = c(FG);
        t.colors.accent = c(SELECTED);
        t.colors.accent_foreground = c(FG);
        t.colors.list_hover = c(ELEVATED);
        t.colors.list_active = c(SELECTED);
        t.colors.ring = c(ACCENT);
        t.colors.caret = c(FG);
        t.colors.selection = gpui::hsla(235. / 360., 0.55, 0.6, 0.35);
        t.colors.sidebar = c(PANEL);
        t.colors.sidebar_border = c(BORDER);
        t.colors.popover = c(PANEL);
        t.colors.popover_foreground = c(FG);
        t.colors.title_bar = c(BG);
        t.colors.scrollbar = gpui::transparent_black();
        t.colors.scrollbar_thumb = c(BORDER_STRONG);
        t.colors.scrollbar_thumb_hover = c(SUBTLE_FG);
        t.font_size = px(13.);
        t.radius = px(6.);
    });
}
