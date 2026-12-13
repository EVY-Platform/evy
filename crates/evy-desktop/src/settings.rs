//! Desktop settings: window, menus and key bindings, theme, layout, per-view styling, text
//! formatting, shutdown and the engine's async runtime. Packaged in `config/desktop.json`, embedded
//! at compile time so they never depend on the working directory, deserialized into strict types
//! (every field required, unknown fields rejected) and validated once. Durations carry their unit
//! in the field name (`_ms`, `_secs`); lengths are logical pixels unless the name says `rems`.
//!
//! The real app ([`crate::init`] from `main`) and headless or test startup read the same snapshot
//! through [`desktop`]. A malformed resource is a build defect: the unit tests parse and validate
//! it, so it fails `cargo test` before it can ship.

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use gpui::{Hsla, Keystroke, OperatingSystem, Pixels, Rems, px, rems};
use gpui_kit::component::ThemeMode;
use serde::{Deserialize, Deserializer};

/// `config/desktop.json`.
pub const DESKTOP_JSON: &str = include_str!("../../../config/desktop.json");

static PACKAGED: LazyLock<DesktopSettings> = LazyLock::new(|| {
    let name = "config/desktop.json";
    let settings = DesktopSettings::parse(DESKTOP_JSON)
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    settings
        .validate()
        .unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    settings
});

/// The packaged desktop settings. Panics with the resource name if they are invalid: only a broken
/// build can fail.
pub fn desktop() -> &'static DesktopSettings {
    &PACKAGED
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSettings {
    pub window: WindowSettings,
    pub keybindings: Vec<KeyBindingSetting>,
    /// Key chords as the views print them beside a control.
    pub shortcut_hints: ShortcutHints,
    pub menus: Vec<MenuSetting>,
    pub theme: ThemeSettings,
    pub layout: LayoutSettings,
    pub sidebar: SidebarSettings,
    pub chat: ChatSettings,
    pub debug_panel: DebugPanelSettings,
    pub formatting: FormattingSettings,
    pub shutdown: ShutdownSettings,
    pub engine_runtime: EngineRuntimeSettings,
}

// ---- window ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSettings {
    /// `{name}` is the host's display name.
    pub title_format: String,
    pub size: SizeSetting,
    pub minimum_size: SizeSetting,
    pub placement: PlacementSettings,
    pub titlebar: TitlebarSettings,
    pub chrome: ChromeSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizeSetting {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointSetting {
    pub x: f32,
    pub y: f32,
}

/// Instances on one Mac open at one of `positions` places around the centre, picked from the
/// host name, `step` apart, so two hosts do not open on top of each other.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementSettings {
    pub positions: u32,
    pub step: PointSetting,
    /// The window's origin is kept at or beyond this on both axes.
    pub origin_floor: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitlebarSettings {
    pub appears_transparent: bool,
    /// The app's own header strips move the window.
    pub app_owns_drag: bool,
    pub traffic_light_position: PointSetting,
}

/// Window chrome gestures on the header strips.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChromeSettings {
    /// Clicks that fit the window to its display.
    pub fit_click_count: usize,
    /// The press a window drag may start from (not the later clicks of a multi-click).
    pub drag_click_count: usize,
    /// Pointer travel, on either axis, before a press becomes a window drag.
    #[serde(deserialize_with = "pixels")]
    pub drag_threshold: Pixels,
}

// ---- menus and key bindings -----------------------------------------------------------------------

/// The app actions a key binding or menu item can trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAction {
    ToggleDebugPanel,
    Quit,
    ToggleFullscreen,
    FitScreen,
    NewChat,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyBindingSetting {
    /// GPUI keystroke syntax, chords separated by spaces (`cmd-d`, `ctrl-cmd-f`).
    pub keys: String,
    pub action: AppAction,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutHints {
    pub new_chat: String,
    pub toggle_debug_panel: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuSetting {
    pub title: String,
    pub items: Vec<MenuItemSetting>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuItemSetting {
    pub label: String,
    pub action: AppAction,
}

// ---- theme ----------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSettings {
    pub mode: ThemeMode,
    pub palette: Palette,
    pub selection: SelectionSetting,
    /// The theme's base font size; it is also the window's rem.
    #[serde(deserialize_with = "pixels")]
    pub font_size: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
    /// Monospace face for ids, paths and the log.
    pub mono_font: String,
    pub text: TextSizes,
    /// The spacing scale for paddings, margins and gaps, in rems of the base font size.
    #[serde(rename = "spacing_rems")]
    pub spacing: Spacing,
    #[serde(deserialize_with = "pixels")]
    pub border_width: Pixels,
    /// Diameter of a status dot (chat header, peers).
    #[serde(deserialize_with = "pixels")]
    pub status_dot: Pixels,
}

/// Colours as `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Palette {
    /// Window background (chat).
    #[serde(deserialize_with = "color")]
    pub background: Hsla,
    /// Sidebar, debug panel, composer.
    #[serde(deserialize_with = "color")]
    pub panel: Hsla,
    /// Hover, inputs, selected rows.
    #[serde(deserialize_with = "color")]
    pub elevated: Hsla,
    /// Selected sidebar row, active segment.
    #[serde(deserialize_with = "color")]
    pub selected: Hsla,
    /// My messages.
    #[serde(deserialize_with = "color")]
    pub bubble: Hsla,
    #[serde(deserialize_with = "color")]
    pub border: Hsla,
    #[serde(deserialize_with = "color")]
    pub border_strong: Hsla,
    #[serde(deserialize_with = "color")]
    pub foreground: Hsla,
    #[serde(deserialize_with = "color")]
    pub secondary_foreground: Hsla,
    #[serde(deserialize_with = "color")]
    pub muted_foreground: Hsla,
    #[serde(deserialize_with = "color")]
    pub subtle_foreground: Hsla,
    #[serde(deserialize_with = "color")]
    pub accent: Hsla,
    #[serde(deserialize_with = "color")]
    pub accent_hover: Hsla,
    #[serde(deserialize_with = "color")]
    pub green: Hsla,
    #[serde(deserialize_with = "color")]
    pub yellow: Hsla,
    #[serde(deserialize_with = "color")]
    pub red: Hsla,
    #[serde(deserialize_with = "color")]
    pub scrollbar_track: Hsla,
}

/// Text selection highlight.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionSetting {
    pub hue_degrees: f32,
    pub saturation: f32,
    pub lightness: f32,
    pub alpha: f32,
}

impl SelectionSetting {
    pub fn hsla(&self) -> Hsla {
        // Degrees to GPUI's unit hue.
        gpui::hsla(
            self.hue_degrees / 360.,
            self.saturation,
            self.lightness,
            self.alpha,
        )
    }
}

/// Explicit text sizes. The theme's rem is its base font size, so GPUI's `text_xs()` would be
/// smaller than intended; the views use these instead.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSizes {
    #[serde(deserialize_with = "pixels")]
    pub xs: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub sm: Pixels,
    /// Message text in the chat.
    #[serde(deserialize_with = "pixels")]
    pub message: Pixels,
    /// Monospace values in the debug panel and the log.
    #[serde(deserialize_with = "pixels")]
    pub mono: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spacing {
    #[serde(deserialize_with = "rem_length")]
    pub xxs: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub xs: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub sm: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub md: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub lg: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub xl: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub xxl: Rems,
    #[serde(deserialize_with = "rem_length")]
    pub xxxl: Rems,
}

// ---- layout ---------------------------------------------------------------------------------------

/// Column widths and the header band, in logical pixels (the root view does arithmetic on them).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutSettings {
    /// Height of the header row (title bar area); the sidebar top and debug header match it.
    pub header_height: f32,
    pub sidebar: PanelWidth,
    pub debug_panel: PanelWidth,
    /// Chat column kept between the sidebar and the debug panel.
    pub min_chat_width: f32,
    pub divider: DividerSettings,
    /// Readable width of the message column and composer.
    pub content_max_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelWidth {
    /// Width until I drag its divider.
    pub width: f32,
    /// Narrowest it still shows its content usefully.
    pub min_width: f32,
}

/// The drag handle beside the sidebar, and the one beside the debug panel.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DividerSettings {
    pub width: f32,
    /// The visible line in its middle.
    pub line_width: f32,
}

// ---- views ----------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarSettings {
    /// Room left of the host name for the traffic lights.
    #[serde(deserialize_with = "pixels")]
    pub titlebar_leading_inset: Pixels,
    pub row: RowSettings,
    pub new_chat: NewChatSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowSettings {
    #[serde(deserialize_with = "pixels")]
    pub height: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChatSettings {
    #[serde(deserialize_with = "pixels")]
    pub height: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
    /// The "+" glyph.
    #[serde(deserialize_with = "pixels")]
    pub icon_size: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSettings {
    pub header: ChatHeaderSettings,
    pub switcher: SwitcherSettings,
    pub debug_toggle: ControlSettings,
    pub missed_schedule: MissedScheduleSettings,
    pub messages: MessagesSettings,
    pub bubble: BubbleSettings,
    pub reply: ReplySettings,
    pub composer: ComposerSettings,
    pub empty_state: EmptyStateSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHeaderSettings {
    /// Between the title and the status line.
    #[serde(deserialize_with = "pixels")]
    pub title_gap: Pixels,
    /// Between the status dot and its text.
    #[serde(deserialize_with = "pixels")]
    pub status_gap: Pixels,
}

/// The `Pi | Hermes` segmented control.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitcherSettings {
    #[serde(deserialize_with = "pixels")]
    pub padding: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub gap: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
    pub segment: ControlSettings,
}

/// A compact header control.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlSettings {
    #[serde(deserialize_with = "pixels")]
    pub padding_x: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub height: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissedScheduleSettings {
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagesSettings {
    /// The list's own row padding; rows space themselves.
    #[serde(deserialize_with = "pixels")]
    pub row_padding: Pixels,
    /// Above my first message.
    #[serde(deserialize_with = "pixels")]
    pub first_padding_top: Pixels,
    /// Above each later message of mine: a new exchange gets more room than a reply.
    #[serde(deserialize_with = "pixels")]
    pub exchange_padding_top: Pixels,
}

/// My messages.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BubbleSettings {
    /// Widest bubble, as a fraction of the message column.
    pub max_width_fraction: f32,
    #[serde(deserialize_with = "pixels")]
    pub padding_x: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub padding_y: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub line_height: Pixels,
}

/// EVY's replies.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplySettings {
    #[serde(deserialize_with = "pixels")]
    pub padding_top: Pixels,
    /// Between tool statuses, the text and the tag.
    #[serde(deserialize_with = "pixels")]
    pub gap: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub line_height: Pixels,
    pub tag: TagSettings,
}

/// The runtime and origin pills under a reply.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagSettings {
    #[serde(deserialize_with = "pixels")]
    pub text_size: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub padding_x: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub padding_y: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerSettings {
    /// The message box grows from `min_lines` to `max_lines`, then scrolls.
    pub min_lines: usize,
    pub max_lines: usize,
    #[serde(deserialize_with = "pixels")]
    pub radius: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub hint_padding_left: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub hint_padding_right: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyStateSettings {
    #[serde(deserialize_with = "pixels")]
    pub title_size: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugPanelSettings {
    /// Log lines kept in memory and shown.
    pub log_cap: usize,
    /// A panel scrolled to within this of its end follows new log lines.
    #[serde(deserialize_with = "pixels")]
    pub follow_threshold: Pixels,
    /// How long "Copied" replaces "Copy my host ID".
    #[serde(rename = "copy_feedback_ms", deserialize_with = "millis")]
    pub copy_feedback: Duration,
    #[serde(deserialize_with = "pixels")]
    pub peer_card_radius: Pixels,
    pub field: FieldSettings,
    pub log: LogSettings,
}

/// A key and value row.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSettings {
    #[serde(deserialize_with = "pixels")]
    pub line_height: Pixels,
    #[serde(deserialize_with = "pixels")]
    pub key_width: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSettings {
    #[serde(deserialize_with = "pixels")]
    pub line_height: Pixels,
    /// The level column.
    #[serde(deserialize_with = "pixels")]
    pub level_width: Pixels,
}

// ---- formatting -----------------------------------------------------------------------------------

/// Text formats. Templates name their placeholders in braces; times are UTC.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormattingSettings {
    /// January first.
    pub months: Vec<String>,
    /// `{month}` and `{day}`.
    pub short_date: String,
    /// chrono `strftime` syntax.
    pub clock: String,
    /// `{clock}` and `{ago}`.
    pub timestamp: String,
    pub age: AgeSettings,
    pub thousands: ThousandsSettings,
    pub duration: DurationFormat,
}

/// Ages count whole units of the largest unit that fits (the first unit below that).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgeSettings {
    /// Ascending.
    pub units: Vec<AgeUnit>,
    /// The sidebar shows the date instead from this age on.
    pub compact_date_after_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgeUnit {
    pub secs: u64,
    /// Sidebar form; `{n}` is the count.
    pub compact: String,
    /// Debug panel form; `{n}` is the count.
    pub verbose: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThousandsSettings {
    /// Digits per group.
    pub group: usize,
    pub separator: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationFormat {
    /// Durations from this many milliseconds on are shown in seconds.
    pub seconds_from_ms: u64,
    pub seconds_decimals: usize,
    /// `{n}` milliseconds.
    pub millis: String,
    /// `{n}` seconds.
    pub seconds: String,
}

// ---- process --------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShutdownSettings {
    /// Longest the app waits for the engine to finish shutting down before it quits anyway.
    #[serde(rename = "cap_ms", deserialize_with = "millis")]
    pub cap: Duration,
}

/// The tokio runtime the engine runs on, beside GPUI's main thread.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineRuntimeSettings {
    pub worker_threads: usize,
    pub thread_name: String,
    /// How long tasks get to finish if GPUI ever returns from its loop.
    #[serde(rename = "shutdown_timeout_ms", deserialize_with = "millis")]
    pub shutdown_timeout: Duration,
}

// ---- parsing --------------------------------------------------------------------------------------

fn millis<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    u64::deserialize(d).map(Duration::from_millis)
}

fn pixels<'de, D: Deserializer<'de>>(d: D) -> Result<Pixels, D::Error> {
    f32::deserialize(d).map(px)
}

fn rem_length<'de, D: Deserializer<'de>>(d: D) -> Result<Rems, D::Error> {
    f32::deserialize(d).map(rems)
}

fn color<'de, D: Deserializer<'de>>(d: D) -> Result<Hsla, D::Error> {
    let text = String::deserialize(d)?;
    parse_color(&text).map_err(serde::de::Error::custom)
}

/// `#rrggbb` (opaque) or `#rrggbbaa`.
fn parse_color(text: &str) -> Result<Hsla> {
    let hex = text
        .strip_prefix('#')
        .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    let value = hex.and_then(|h| u32::from_str_radix(h, 16).ok().map(|v| (h.len(), v)));
    match value {
        Some((6, v)) => Ok(gpui::rgb(v).into()),
        Some((8, v)) => Ok(gpui::rgba(v).into()),
        _ => bail!("expected #rrggbb or #rrggbbaa, got {text:?}"),
    }
}

impl DesktopSettings {
    /// Parse a desktop settings document (strict: every field required, none unknown). Call
    /// [`Self::validate`] before using it.
    pub fn parse(text: &str) -> Result<Self> {
        Ok(serde_json::from_str(text)?)
    }

    /// Positive sizes, durations and counts, minimums within their defaults, well-formed key
    /// chords and templates. Errors name the setting.
    pub fn validate(&self) -> Result<()> {
        let w = &self.window;
        for (what, size) in [
            ("window size", w.size),
            ("window minimum size", w.minimum_size),
        ] {
            ensure!(
                positive(size.width) && positive(size.height),
                "the {what} must be positive"
            );
        }
        ensure!(
            w.minimum_size.width <= w.size.width && w.minimum_size.height <= w.size.height,
            "the window minimum size must not exceed the window size"
        );
        ensure!(
            w.title_format.contains("{name}"),
            "the window title format must contain {{name}}"
        );
        ensure!(
            w.placement.positions > 0,
            "the window placement positions must be positive"
        );
        ensure!(
            w.placement.step.x.is_finite()
                && w.placement.step.y.is_finite()
                && w.placement.origin_floor.is_finite(),
            "the window placement step and origin floor must be finite"
        );
        ensure!(
            w.chrome.fit_click_count > 0 && w.chrome.drag_click_count > 0,
            "the window chrome click counts must be positive"
        );
        ensure!(
            w.chrome.fit_click_count != w.chrome.drag_click_count,
            "the window chrome fit click count must differ from the drag click count"
        );

        ensure!(!self.keybindings.is_empty(), "the key bindings are empty");
        for binding in &self.keybindings {
            let chords: Vec<&str> = binding.keys.split_whitespace().collect();
            ensure!(!chords.is_empty(), "a key binding has no keys");
            for chord in chords {
                if let Err(e) = Keystroke::parse_with_os(chord, OperatingSystem::Mac) {
                    bail!("the key binding {:?} is invalid: {e}", binding.keys);
                }
            }
        }
        let hints = &self.shortcut_hints;
        ensure!(
            !hints.new_chat.is_empty() && !hints.toggle_debug_panel.is_empty(),
            "the shortcut hints must not be empty"
        );
        ensure!(!self.menus.is_empty(), "the menus are empty");
        for menu in &self.menus {
            ensure!(!menu.title.is_empty(), "a menu title is empty");
            ensure!(!menu.items.is_empty(), "the {:?} menu is empty", menu.title);
            for item in &menu.items {
                ensure!(
                    !item.label.is_empty(),
                    "a {:?} menu item label is empty",
                    menu.title
                );
            }
        }

        let t = &self.theme;
        let s = &t.selection;
        ensure!(
            (0. ..360.).contains(&s.hue_degrees),
            "the theme selection hue must be in [0, 360) degrees"
        );
        for (what, value) in [
            ("saturation", s.saturation),
            ("lightness", s.lightness),
            ("alpha", s.alpha),
        ] {
            ensure!(
                (0. ..=1.).contains(&value),
                "the theme selection {what} must be in [0, 1]"
            );
        }
        ensure!(!t.mono_font.is_empty(), "the theme mono font is empty");
        let sp = &t.spacing;
        let spacing = [sp.xxs, sp.xs, sp.sm, sp.md, sp.lg, sp.xl, sp.xxl, sp.xxxl];
        ensure!(
            spacing.iter().all(|r| positive(r.0)) && spacing.windows(2).all(|p| p[0].0 < p[1].0),
            "the theme spacing scale must be positive and ascending"
        );

        let l = &self.layout;
        for (what, value) in [
            ("layout header height", l.header_height),
            ("layout sidebar width", l.sidebar.width),
            ("layout sidebar minimum width", l.sidebar.min_width),
            ("layout debug panel width", l.debug_panel.width),
            ("layout debug panel minimum width", l.debug_panel.min_width),
            ("layout minimum chat width", l.min_chat_width),
            ("layout divider width", l.divider.width),
            ("layout divider line width", l.divider.line_width),
            ("layout content maximum width", l.content_max_width),
        ] {
            ensure!(positive(value), "the {what} must be positive");
        }
        for (what, panel) in [("sidebar", l.sidebar), ("debug panel", l.debug_panel)] {
            ensure!(
                panel.min_width <= panel.width,
                "the layout {what} minimum width must not exceed its width"
            );
        }
        ensure!(
            l.divider.line_width <= l.divider.width,
            "the layout divider line width must not exceed the divider width"
        );

        let c = &self.chat;
        ensure!(
            c.composer.min_lines > 0 && c.composer.min_lines <= c.composer.max_lines,
            "the chat composer lines must be positive with the minimum not above the maximum"
        );
        ensure!(
            c.bubble.max_width_fraction > 0. && c.bubble.max_width_fraction <= 1.,
            "the chat bubble maximum width fraction must be in (0, 1]"
        );
        for (what, value) in [
            ("theme font size", t.font_size),
            ("theme extra small text size", t.text.xs),
            ("theme small text size", t.text.sm),
            ("theme message text size", t.text.message),
            ("theme mono text size", t.text.mono),
            ("theme status dot", t.status_dot),
            ("window chrome drag threshold", w.chrome.drag_threshold),
            ("sidebar row height", self.sidebar.row.height),
            ("sidebar new chat height", self.sidebar.new_chat.height),
            (
                "sidebar new chat icon size",
                self.sidebar.new_chat.icon_size,
            ),
            ("chat switcher segment height", c.switcher.segment.height),
            ("chat debug toggle height", c.debug_toggle.height),
            ("chat bubble line height", c.bubble.line_height),
            ("chat reply line height", c.reply.line_height),
            ("chat reply tag text size", c.reply.tag.text_size),
            ("chat empty state title size", c.empty_state.title_size),
            (
                "debug panel field line height",
                self.debug_panel.field.line_height,
            ),
            (
                "debug panel field key width",
                self.debug_panel.field.key_width,
            ),
            (
                "debug panel log line height",
                self.debug_panel.log.line_height,
            ),
            (
                "debug panel log level width",
                self.debug_panel.log.level_width,
            ),
        ] {
            ensure!(positive(value.as_f32()), "the {what} must be positive");
        }

        let d = &self.debug_panel;
        ensure!(d.log_cap > 0, "the debug panel log cap must be positive");
        ensure!(
            !d.copy_feedback.is_zero(),
            "the debug panel copy feedback must be positive"
        );

        let f = &self.formatting;
        ensure!(
            f.months.len() == 12 && f.months.iter().all(|m| !m.is_empty()),
            "the formatting months must be 12 non-empty labels, January first"
        );
        ensure!(
            f.short_date.contains("{month}") && f.short_date.contains("{day}"),
            "the formatting short date must contain {{month}} and {{day}}"
        );
        ensure!(!f.clock.is_empty(), "the formatting clock is empty");
        if chrono::format::StrftimeItems::new(&f.clock)
            .parse()
            .is_err()
        {
            bail!("the formatting clock {:?} is not a valid format", f.clock);
        }
        ensure!(
            f.timestamp.contains("{clock}") && f.timestamp.contains("{ago}"),
            "the formatting timestamp must contain {{clock}} and {{ago}}"
        );
        let units = &f.age.units;
        ensure!(
            !units.is_empty() && units.iter().all(|u| u.secs > 0),
            "the formatting age units must be positive"
        );
        ensure!(
            units.windows(2).all(|p| p[0].secs < p[1].secs),
            "the formatting age units must be ascending"
        );
        ensure!(
            units.iter().all(|u| u.verbose.contains("{n}")),
            "every formatting age verbose form must contain {{n}}"
        );
        ensure!(
            f.age.compact_date_after_secs > 0,
            "the formatting compact date age must be positive"
        );
        ensure!(
            f.thousands.group > 0,
            "the formatting thousands group must be positive"
        );
        ensure!(
            f.duration.seconds_from_ms > 0,
            "the formatting duration seconds threshold must be positive"
        );
        ensure!(
            f.duration.millis.contains("{n}") && f.duration.seconds.contains("{n}"),
            "the formatting duration forms must contain {{n}}"
        );

        ensure!(
            !self.shutdown.cap.is_zero(),
            "the shutdown cap must be positive"
        );
        let r = &self.engine_runtime;
        ensure!(
            r.worker_threads > 0,
            "the engine runtime worker threads must be positive"
        );
        ensure!(
            !r.thread_name.is_empty(),
            "the engine runtime thread name is empty"
        );
        ensure!(
            !r.shutdown_timeout.is_zero(),
            "the engine runtime shutdown timeout must be positive"
        );
        Ok(())
    }
}

fn positive(value: f32) -> bool {
    value.is_finite() && value > 0.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_parse_with_and_without_alpha() {
        assert_eq!(
            parse_color("#0f1011").unwrap(),
            Hsla::from(gpui::rgb(0x0f1011))
        );
        assert_eq!(parse_color("#00000000").unwrap(), gpui::transparent_black());
        for bad in ["0f1011", "#0f101", "#0f10111", "#gggggg", ""] {
            assert!(parse_color(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn packaged_settings_load() {
        desktop();
    }
}
