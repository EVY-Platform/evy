//! EVY desktop app (GPUI). The views depend only on `evy_host::api` types, channel ends and
//! `evy_host::store::Store` reads, so tests can drive them without an engine.
//!
//! Entry points for the binary:
//!
//! ```ignore
//! gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
//!     evy_desktop::init(cx);
//!     evy_desktop::open_main_window(engine_handle, &name, fullscreen, cx).detach_and_log_err(cx);
//!     cx.activate(true);
//! });
//! ```

pub mod app_view;
pub mod chat_view;
pub mod chrome;
pub mod debug_panel;
pub mod format;
pub mod sidebar;
pub mod theme;

use anyhow::Result;
use evy_host::engine::EngineHandle;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, KeyBinding, Menu, MenuItem, Pixels,
    Point, Task, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use crate::app_view::AppView;

gpui::actions!(
    evy,
    [
        /// Show or hide the debug panel (cmd-D).
        ToggleDebugPanel,
        /// Graceful quit: `Command::Shutdown`, wait for `done` (cmd-Q, cmd-W, window close).
        Quit,
        /// Native macOS full screen (ctrl-cmd-F).
        ToggleFullscreen,
        /// Fill the usable area of the current display or restore the previous frame.
        FitScreen,
        /// Start a new chat (cmd-N).
        NewChat,
    ]
);

/// Default window size.
pub const WINDOW_SIZE: (f32, f32) = (1280., 800.);
/// Height of the header row (title bar area); the sidebar top and debug header match it.
pub const HEADER_HEIGHT: f32 = 52.;

/// Initialize gpui-kit, the theme, key bindings and the app menu. Call once, before opening
/// windows.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    theme::apply(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-d", ToggleDebugPanel, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", Quit, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("cmd-n", NewChat, None),
    ]);
    cx.set_menus([
        Menu::new("EVY").items([MenuItem::action("Quit EVY", Quit)]),
        Menu::new("View").items([
            MenuItem::action("New Chat", NewChat),
            MenuItem::action("Toggle Debug Panel", ToggleDebugPanel),
            MenuItem::action("Toggle Full Screen", ToggleFullscreen),
        ]),
    ]);
}

/// Window title for a host: `EVY — <name>`.
pub fn window_title(name: &str) -> String {
    format!("EVY — {name}")
}

/// Offset from the centred position so two instances on one Mac do not open on top of each
/// other. Deterministic per name; consecutive names ("A", "B") land 60 px apart.
pub fn instance_offset(name: &str) -> Point<Pixels> {
    let k = name.bytes().map(u32::from).sum::<u32>() % 8;
    let step = k as f32 - 3.5;
    point(px(step * 60.), px(step * 30.))
}

/// 1280×800, centred and offset per instance name, dark transparent title bar, optional native
/// full screen.
pub fn window_options(name: &str, fullscreen: bool, cx: &App) -> WindowOptions {
    let (w, h) = WINDOW_SIZE;
    let mut bounds = Bounds::centered(None, size(px(w), px(h)), cx);
    let offset = instance_offset(name);
    bounds.origin.x = (bounds.origin.x + offset.x).max(px(0.));
    bounds.origin.y = (bounds.origin.y + offset.y).max(px(0.));
    WindowOptions {
        window_bounds: Some(if fullscreen {
            WindowBounds::Fullscreen(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        titlebar: Some(TitlebarOptions {
            title: Some(window_title(name).into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(18.), px(19.))),
        }),
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        window_min_size: Some(size(px(720.), px(480.))),
        ..Default::default()
    }
}

/// Open the main window with the root view built from the engine's handle. Resolves once the
/// window is open.
pub fn open_main_window(
    handle: EngineHandle,
    name: &str,
    fullscreen: bool,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<AppView>)>> {
    let options = window_options(name, fullscreen, cx);
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| AppView::new(handle, window, cx))
    })
}
