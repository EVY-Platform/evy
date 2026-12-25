//! EVY desktop app (GPUI). The views talk to the engine only through the channel ends of an
//! [`EngineHandle`](evy_host::engine::EngineHandle); saved chats arrive as replies to history requests.
//!
//! Entry points for the binary:
//!
//! ```ignore
//! gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
//!     evy_desktop::init(cx);
//!     evy_desktop::open_main_window(starter_ends, name, fullscreen, cx).detach_and_log_err(cx);
//!     cx.activate(true);
//! });
//! ```

pub mod actions;
pub mod app_view;
pub mod chat_view;
mod chrome;
mod composer;
pub mod debug_panel;
mod drafts;
pub mod format;
mod gone;
mod history;
mod panel;
pub mod settings;
pub mod sidebar;
pub mod start_view;
pub mod theme;
pub mod tools_panel;

use anyhow::Result;
use evy_host::config::Settings;
use gpui::{
    Action, AnyWindowHandle, App, AppContext as _, Bounds, Entity, KeyBinding, Menu, MenuItem,
    Pixels, Point, Task, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use crate::actions::{
    FitScreen, NewChat, Quit, ToggleDebugPanel, ToggleFullscreen, ToggleToolsPanel,
};
use crate::settings::AppAction;
use crate::start_view::{StartView, StarterEnds};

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
        AppAction::ToggleToolsPanel => Box::new(ToggleToolsPanel),
        AppAction::Quit => Box::new(Quit),
        AppAction::ToggleFullscreen => Box::new(ToggleFullscreen),
        AppAction::FitScreen => Box::new(FitScreen),
        AppAction::NewChat => Box::new(NewChat),
    }
}

fn menu_item(label: String, action: AppAction) -> MenuItem {
    match action {
        AppAction::ToggleDebugPanel => MenuItem::action(label, ToggleDebugPanel),
        AppAction::ToggleToolsPanel => MenuItem::action(label, ToggleToolsPanel),
        AppAction::Quit => MenuItem::action(label, Quit),
        AppAction::ToggleFullscreen => MenuItem::action(label, ToggleFullscreen),
        AppAction::FitScreen => MenuItem::action(label, FitScreen),
        AppAction::NewChat => MenuItem::action(label, NewChat),
    }
}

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

/// Opens the window and asks for the first start. `name` places the window and titles it until the
/// settings are resolved (`None`: the packaged name).
pub fn open_main_window(
    starter: StarterEnds,
    name: Option<&str>,
    fullscreen: bool,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<StartView>)>> {
    let packaged = Settings::defaults();
    let name = name.unwrap_or_else(|| packaged.host().name());
    let options = window_options(name, fullscreen, cx);
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| StartView::new(starter, window, cx))
    })
}
