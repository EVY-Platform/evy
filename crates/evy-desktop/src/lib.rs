//! EVY desktop app (GPUI). The views depend only on `evy_host::api` types and the channel ends of
//! an [`EngineHandle`]; saved chats arrive as replies to history requests. Tests drive them with a
//! fake engine and never need a database.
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
mod chrome;
pub mod debug_panel;
pub mod format;
mod history;
pub mod settings;
pub mod sidebar;
pub mod theme;

/// The shared test waits (`config/fixtures/defaults.json`).
#[cfg(test)]
#[path = "../../test-support/timing.rs"]
mod timing;

use anyhow::Result;
use evy_host::engine::EngineHandle;
use gpui::{
    Action, AnyWindowHandle, App, AppContext as _, Bounds, Entity, KeyBinding, Menu, MenuItem,
    Pixels, Point, Task, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use crate::app_view::AppView;
use crate::settings::AppAction;

gpui::actions!(
    evy,
    [
        /// Show or hide the debug panel.
        ToggleDebugPanel,
        /// Graceful quit: `Command::Shutdown`, wait for `done` (its key bindings, window close).
        Quit,
        /// Native full screen.
        ToggleFullscreen,
        /// Fill the usable area of the current display or restore the previous frame.
        FitScreen,
        /// Start a new chat.
        NewChat,
    ]
);

/// Initialize gpui-kit, the theme, key bindings and the app menu from the packaged desktop
/// settings. Call once, before opening windows.
pub fn init(cx: &mut App) {
    init_with(settings::desktop(), cx);
}

/// [`init`] with other settings, which must have passed [`settings::DesktopSettings::validate`].
/// The views of this app read their theme, layout, view values and shortcut hints from them;
/// the window options, text formats and process settings stay packaged.
pub fn init_with(settings: &'static settings::DesktopSettings, cx: &mut App) {
    cx.set_global(settings::Installed(settings));
    gpui_kit::init(cx);
    theme::apply(&settings.theme, cx);
    // Keys in the settings' OS spelling, so a binding matches the keys its hint prints.
    let bindings: Vec<KeyBinding> = settings
        .installed_keybindings()
        .expect("validated settings parse their key bindings")
        .into_iter()
        .map(|(keys, action)| {
            KeyBinding::load(&keys, boxed_action(action), None, false, None, cx)
                .expect("canonical key spellings load")
        })
        .collect();
    cx.bind_keys(bindings);
    cx.set_menus(settings.menus.iter().map(|menu| {
        Menu::new(menu.title.clone()).items(
            menu.items
                .iter()
                .map(|item| menu_item(item.label.clone(), item.action)),
        )
    }));
}

fn boxed_action(action: AppAction) -> Box<dyn Action> {
    match action {
        AppAction::ToggleDebugPanel => Box::new(ToggleDebugPanel),
        AppAction::Quit => Box::new(Quit),
        AppAction::ToggleFullscreen => Box::new(ToggleFullscreen),
        AppAction::FitScreen => Box::new(FitScreen),
        AppAction::NewChat => Box::new(NewChat),
    }
}

fn menu_item(label: String, action: AppAction) -> MenuItem {
    match action {
        AppAction::ToggleDebugPanel => MenuItem::action(label, ToggleDebugPanel),
        AppAction::Quit => MenuItem::action(label, Quit),
        AppAction::ToggleFullscreen => MenuItem::action(label, ToggleFullscreen),
        AppAction::FitScreen => MenuItem::action(label, FitScreen),
        AppAction::NewChat => MenuItem::action(label, NewChat),
    }
}

/// Window title for a host, from the settings' title format (`EVY — <name>`).
pub fn window_title(name: &str) -> String {
    settings::desktop()
        .window
        .title_format
        .replace("{name}", name)
}

/// Offset from the centred position so two instances on one Mac do not open on top of each
/// other. Deterministic per name: one of the placement positions, spread evenly around the centre,
/// so consecutive names ("A", "B") land one step apart.
pub fn instance_offset(name: &str) -> Point<Pixels> {
    let placement = &settings::desktop().window.placement;
    let k = name.bytes().map(u32::from).sum::<u32>() % placement.positions;
    let centre = (placement.positions - 1) as f32 / 2.;
    let step = k as f32 - centre;
    point(px(step * placement.step.x), px(step * placement.step.y))
}

/// The settings' window size, centred and offset per instance name, with the settings' title bar
/// and minimum size; optionally native full screen.
pub fn window_options(name: &str, fullscreen: bool, cx: &App) -> WindowOptions {
    let window = &settings::desktop().window;
    let size_of = |s: settings::SizeSetting| size(px(s.width), px(s.height));
    let mut bounds = Bounds::centered(None, size_of(window.size), cx);
    let offset = instance_offset(name);
    let floor = px(window.placement.origin_floor);
    bounds.origin.x = (bounds.origin.x + offset.x).max(floor);
    bounds.origin.y = (bounds.origin.y + offset.y).max(floor);
    let lights = window.titlebar.traffic_light_position;
    WindowOptions {
        window_bounds: Some(if fullscreen {
            WindowBounds::Fullscreen(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        titlebar: Some(TitlebarOptions {
            title: Some(window_title(name).into()),
            appears_transparent: window.titlebar.appears_transparent,
            traffic_light_position: Some(point(px(lights.x), px(lights.y))),
        }),
        app_owns_titlebar_drag: window.titlebar.app_owns_drag,
        window_min_size: Some(size_of(window.minimum_size)),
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
