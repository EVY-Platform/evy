//! Linear palette (owner: Task 5), copied from the GPUI spike. Applied on top of gpui-kit's dark
//! theme.

use gpui::{App, Hsla, px, rgb};
use gpui_kit::component::{Theme, ThemeMode};

pub mod palette {
    pub const BG: u32 = 0x0f1011; // window background
    pub const PANEL: u32 = 0x151618; // side panel / composer
    pub const ELEVATED: u32 = 0x1c1d21; // hover, inputs
    pub const BORDER: u32 = 0x23252a;
    pub const FG: u32 = 0xf7f8f8;
    pub const MUTED_FG: u32 = 0x8a8f98;
    pub const ACCENT: u32 = 0x5e6ad2; // Linear indigo
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn apply(cx: &mut App) {
    use palette::*;
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        t.colors.background = c(BG);
        t.colors.foreground = c(FG);
        t.colors.border = c(BORDER);
        t.colors.input = c(BORDER);
        t.colors.muted = c(ELEVATED);
        t.colors.muted_foreground = c(MUTED_FG);
        t.colors.primary = c(ACCENT);
        t.colors.primary_hover = c(0x6e79d6);
        t.colors.primary_foreground = c(FG);
        t.colors.ring = c(ACCENT);
        t.colors.caret = c(FG);
        t.colors.sidebar = c(PANEL);
        t.colors.sidebar_border = c(BORDER);
        t.colors.popover = c(PANEL);
        t.colors.title_bar = c(BG);
        t.font_size = px(13.);
        t.radius = px(6.);
    });
}
