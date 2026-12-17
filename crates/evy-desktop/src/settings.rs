//! Desktop settings: window, menus and key bindings, theme, layout, the few view values no shared
//! style covers, text formatting, shutdown and the engine's async runtime. The app embeds
//! `config/desktop.json`, requires every field, rejects unknown fields and validates it once.
//! Durations carry their unit in the field name (`_ms`, `_secs`). Lengths are logical pixels
//! unless the name says `rems`.
//!
//! The real app ([`crate::init`] from `main`) and headless or test startup read the same snapshot
//! through [`desktop`]. [`crate::init_with`] installs another validated snapshot for one app, and the
//! views read it through [`current`]. The configuration tests parse and validate the packaged
//! settings.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use evy_host::config::{Os, PerOs};
use gpui::{App, Global, Hsla, Keystroke, OperatingSystem, Pixels, Rems, rems};
use gpui_kit::component::ThemeMode;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// `config/desktop.json`.
pub const DESKTOP_JSON: &str = include_str!("../../../config/desktop.json");

static PACKAGED: LazyLock<DesktopSettings> = LazyLock::new(|| {
    let name = "config/desktop.json";
    let os = Os::current().unwrap_or_else(|e| panic!("packaged {name} is invalid: {e:#}"));
    let settings = DesktopSettings::parse_for(DESKTOP_JSON, os)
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

/// The settings installed in one app by [`crate::init_with`].
pub(crate) struct Installed(pub(crate) &'static DesktopSettings);

impl Global for Installed {}

/// The settings the views of this app read: the installed snapshot, else the packaged one.
pub fn current(cx: &App) -> &'static DesktopSettings {
    cx.try_global::<Installed>()
        .map_or_else(desktop, |installed| installed.0)
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSettings {
    pub window: WindowSettings,
    /// In declaration order: a control's shortcut hint shows the first binding of its action.
    /// The file stores one list per OS; parsing keeps the list for the OS these settings name.
    pub keybindings: Vec<KeyBindingSetting>,
    pub menus: Vec<MenuSetting>,
    pub theme: ThemeSettings,
    pub layout: LayoutSettings,
    pub sidebar: SidebarSettings,
    pub chat: ChatSettings,
    pub debug_panel: DebugPanelSettings,
    pub formatting: FormattingSettings,
    pub shutdown: ShutdownSettings,
    pub engine_runtime: EngineRuntimeSettings,
    /// The OS `keybindings` and the mono font were resolved for. Hints use its key labels.
    /// Skipped on read: [`Self::parse_for`] sets it after flattening the dictionaries.
    /// [`Os::default`] is only the placeholder until then.
    #[serde(skip)]
    os: Os,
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

impl AppAction {
    /// Actions whose shortcut a control prints beside it: the "New chat" row, and the debug
    /// toggle, the debug panel header and the failed-runtime notice.
    pub const HINTED: [AppAction; 2] = [AppAction::NewChat, AppAction::ToggleDebugPanel];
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

/// Styles shared by every view. Each value has several consumers; a view picks the step it needs.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSettings {
    pub mode: ThemeMode,
    pub palette: Palette,
    pub selection: SelectionSetting,
    /// Monospace face for ids, paths and the log. The file names one face per OS.
    pub mono_font: String,
    pub text: TextSizes,
    /// The spacing scale for paddings, margins and gaps, in rems of the normal text size.
    #[serde(rename = "spacing_rems")]
    pub spacing: Spacing,
    pub radii: Radii,
    /// Every border, and the visible line of a divider.
    pub border_width: Pixels,
    pub line_heights: LineHeights,
    pub control: ControlSettings,
    /// Diameter of a status dot (chat header, peers).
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

/// Explicit text sizes. The window's rem is the normal size, so GPUI's `text_xs()` would be
/// smaller than intended; the views use these instead.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSizes {
    /// Secondary labels, monospace values, the log and reply tags.
    pub small: Pixels,
    /// The theme's base font size and the window's rem: titles, rows and body text.
    pub normal: Pixels,
    /// Message text in the chat.
    pub message: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Radii {
    /// Reply tags and switcher segments.
    pub small: Pixels,
    /// The kit theme's radius, sidebar rows, new chat, header controls, peer cards and notices.
    pub medium: Pixels,
    /// The composer and my message bubbles.
    pub large: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineHeights {
    /// Debug panel fields and the log.
    pub small: Pixels,
    /// My messages and EVY's replies.
    pub message: Pixels,
}

/// Compact controls: sidebar rows, new chat and the debug toggle share the height; the switcher
/// segments and the debug toggle share the padding.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlSettings {
    pub height: Pixels,
    pub padding_x: Pixels,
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
    /// The drag handle beside the sidebar, and the one beside the debug panel. Its visible line
    /// is the theme's border width.
    pub divider_width: f32,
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

// ---- views ----------------------------------------------------------------------------------------

/// What the theme does not cover in each view: positions, hit targets, behaviour and one-off
/// sizes.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarSettings {
    /// Room left of the host name for the traffic lights.
    pub titlebar_leading_inset: Pixels,
    /// The "+" glyph.
    pub new_chat_icon_size: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSettings {
    /// A segment of the `Pi | Hermes` control, inside its padding and border.
    pub switcher_segment_height: Pixels,
    /// Widest bubble of mine, as a fraction of the message column.
    pub bubble_max_width_fraction: f32,
    /// The message box grows from `min` to `max` lines, then scrolls.
    pub composer_lines: ComposerLines,
    /// "Ask EVY anything."
    pub empty_title_size: Pixels,
    pub approval: ApprovalSettings,
}

/// The permission question above the composer and the permissions panel.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSettings {
    /// Tallest the question gets, as a fraction of the chat column. Its text and details scroll
    /// inside; the answer buttons always stay visible.
    pub max_height_fraction: f32,
    /// Tallest the permissions panel gets, as a fraction of the chat column.
    pub panel_max_height_fraction: f32,
    /// The label column of the effect (recipient, message, amount).
    pub fact_label_width: Pixels,
    /// A question that just appeared ignores clicks this long, so a click meant for the question
    /// it replaced cannot answer it.
    #[serde(rename = "arm_delay_ms", deserialize_with = "millis")]
    pub arm_delay: Duration,
    /// How often the remaining time is redrawn while a question waits.
    #[serde(rename = "countdown_tick_ms", deserialize_with = "millis")]
    pub countdown_tick: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerLines {
    pub min: usize,
    pub max: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugPanelSettings {
    /// Log lines kept in memory and shown.
    pub log_cap: usize,
    /// A panel scrolled to within this of its end follows new log lines.
    pub follow_threshold: Pixels,
    /// How long "Copied" replaces "Copy my host ID".
    #[serde(rename = "copy_feedback_ms", deserialize_with = "millis")]
    pub copy_feedback: Duration,
    /// The key column of a key and value row.
    pub field_key_width: Pixels,
    /// The level column of the log.
    pub log_level_width: Pixels,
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
    /// jiff `strftime` syntax (`jiff::fmt::strtime`).
    pub clock: String,
    /// `{clock}` and `{ago}`.
    pub timestamp: String,
    pub age: AgeSettings,
    pub thousands: ThousandsSettings,
    pub duration: DurationFormat,
    pub countdown: CountdownFormat,
    /// How a control or invisible character in text from a runtime is shown; `{hex}` is its code
    /// point in lowercase hex.
    pub escaped_char: String,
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

/// Time left to answer a question, in whole seconds rounded up.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountdownFormat {
    /// Seconds in a minute: from this many seconds on, minutes are shown too.
    pub minute_secs: u64,
    /// `{m}` minutes and `{s}` seconds.
    pub minutes: String,
    /// `{s}` seconds.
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
    /// Parse a desktop settings document for [`Os::current`] (strict: every field required, none
    /// unknown). Call [`Self::validate`] before using it.
    pub fn parse(text: &str) -> Result<Self> {
        Self::parse_for(text, Os::current()?)
    }

    /// Parse a desktop settings document for `os`.
    ///
    /// `keybindings` and `theme.mono_font` are per-OS dictionaries in the file and flat fields
    /// here, so views keep reading `settings.keybindings` and `theme.mono_font`.
    pub fn parse_for(text: &str, os: Os) -> Result<Self> {
        let mut doc: Value = serde_json::from_str(text)?;
        resolve_dictionary(&mut doc, "/keybindings", os)?;
        resolve_dictionary(&mut doc, "/theme/mono_font", os)?;
        let mut settings: Self = serde_json::from_value(doc)?;
        settings.os = os;
        Ok(settings)
    }

    /// The OS these settings were parsed for.
    fn host_os(&self) -> OperatingSystem {
        // GPUI calls this system `Mac`; the config key is `macos`.
        match self.os {
            Os::Macos => OperatingSystem::Mac,
            Os::Linux => OperatingSystem::Linux,
        }
    }

    /// Positive sizes, durations and counts, minimums within their defaults, well-formed key
    /// chords with no chord bound twice and a binding for every hinted action, and templates.
    /// Errors name the setting.
    pub fn validate(&self) -> Result<()> {
        self.window.validate()?;
        self.validate_bindings_and_menus()?;
        self.theme.validate()?;
        self.layout.validate()?;
        ensure!(
            self.theme.border_width.as_f32() <= self.layout.divider_width,
            "the theme border width must not exceed the layout divider width"
        );

        let c = &self.chat;
        ensure!(
            c.composer_lines.min > 0 && c.composer_lines.min <= c.composer_lines.max,
            "the chat composer lines must be positive with the minimum not above the maximum"
        );
        ensure!(
            c.bubble_max_width_fraction > 0. && c.bubble_max_width_fraction <= 1.,
            "the chat bubble maximum width fraction must be in (0, 1]"
        );
        let a = &c.approval;
        for (what, fraction) in [
            (
                "chat approval maximum height fraction",
                a.max_height_fraction,
            ),
            (
                "chat approval panel maximum height fraction",
                a.panel_max_height_fraction,
            ),
        ] {
            ensure!(
                fraction > 0. && fraction <= 1.,
                "the {what} must be in (0, 1]"
            );
        }
        let d = &self.debug_panel;
        for (what, value) in [
            (
                "sidebar new chat icon size",
                self.sidebar.new_chat_icon_size,
            ),
            ("chat switcher segment height", c.switcher_segment_height),
            ("chat empty title size", c.empty_title_size),
            ("chat approval fact label width", a.fact_label_width),
            ("debug panel field key width", d.field_key_width),
            ("debug panel log level width", d.log_level_width),
        ] {
            ensure!(positive(value.as_f32()), "the {what} must be positive");
        }

        ensure!(d.log_cap > 0, "the debug panel log cap must be positive");
        self.formatting.validate()?;
        let r = &self.engine_runtime;
        for (what, duration) in [
            ("debug panel copy feedback", d.copy_feedback),
            ("chat approval arm delay", a.arm_delay),
            ("chat approval countdown tick", a.countdown_tick),
            ("shutdown cap", self.shutdown.cap),
            ("engine runtime shutdown timeout", r.shutdown_timeout),
        ] {
            ensure!(!duration.is_zero(), "the {what} must be positive");
        }
        ensure!(
            r.worker_threads > 0,
            "the engine runtime worker threads must be positive"
        );
        ensure!(
            !r.thread_name.is_empty(),
            "the engine runtime thread name is empty"
        );
        Ok(())
    }

    /// The first binding of `action`, in declaration order, as the OS these settings were parsed
    /// for prints it: each chord through GPUI's keystroke formatter (`⌘N` on macOS, `ctrl-N` on
    /// Linux), chords separated by a space. `None` when the action has no binding or its keys do
    /// not parse ([`Self::validate`] refuses both for a hinted action).
    pub fn shortcut_hint(&self, action: AppAction) -> Option<String> {
        let binding = self.keybindings.iter().find(|b| b.action == action)?;
        let os = self.host_os();
        let chords = parse_keys(&binding.keys, os).ok()?;
        Some(
            chords
                .iter()
                .map(|k| k.display(os).to_string())
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// Each binding's keys in the canonical spelling for the OS these settings were parsed for,
    /// with its action. GPUI would resolve `secondary-` for the OS it runs on; the canonical
    /// spelling never contains it, so the binding matches the keys [`Self::shortcut_hint`] prints
    /// for the settings' OS. Fails on keys that do not parse ([`Self::validate`] refuses them).
    pub fn installed_keybindings(&self) -> Result<Vec<(String, AppAction)>> {
        let os = self.host_os();
        self.keybindings
            .iter()
            .map(|binding| Ok((canonical_keys(&binding.keys, os)?, binding.action)))
            .collect()
    }

    fn validate_bindings_and_menus(&self) -> Result<()> {
        ensure!(!self.keybindings.is_empty(), "the key bindings are empty");
        let mut bound = HashMap::new();
        let os = self.host_os();
        for binding in &self.keybindings {
            // The canonical spelling, so `shift-cmd-k` and `cmd-shift-k` are the same chord.
            let canonical = canonical_keys(&binding.keys, os)?;
            if let Some(other) = bound.insert(canonical, binding.action) {
                bail!(
                    "the key binding {:?} is bound to both {other:?} and {:?}",
                    binding.keys,
                    binding.action
                );
            }
        }
        for action in AppAction::HINTED {
            ensure!(
                bound.values().any(|bound_action| *bound_action == action),
                "the hinted action {action:?} has no key binding"
            );
        }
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
        Ok(())
    }
}

impl WindowSettings {
    fn validate(&self) -> Result<()> {
        for (what, size) in [
            ("window size", self.size),
            ("window minimum size", self.minimum_size),
        ] {
            ensure!(
                positive(size.width) && positive(size.height),
                "the {what} must be positive"
            );
        }
        ensure!(
            self.minimum_size.width <= self.size.width
                && self.minimum_size.height <= self.size.height,
            "the window minimum size must not exceed the window size"
        );
        ensure!(
            self.title_format.contains("{name}"),
            "the window title format must contain {{name}}"
        );
        ensure!(
            self.placement.positions > 0,
            "the window placement positions must be positive"
        );
        ensure!(
            self.placement.step.x.is_finite()
                && self.placement.step.y.is_finite()
                && self.placement.origin_floor.is_finite(),
            "the window placement step and origin floor must be finite"
        );
        ensure!(
            self.chrome.fit_click_count > 0 && self.chrome.drag_click_count > 0,
            "the window chrome click counts must be positive"
        );
        ensure!(
            self.chrome.fit_click_count != self.chrome.drag_click_count,
            "the window chrome fit click count must differ from the drag click count"
        );
        ensure!(
            positive(self.chrome.drag_threshold.as_f32()),
            "the window chrome drag threshold must be positive"
        );
        Ok(())
    }
}

impl ThemeSettings {
    fn validate(&self) -> Result<()> {
        let s = &self.selection;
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
        ensure!(!self.mono_font.is_empty(), "the theme mono font is empty");
        for (what, value) in [
            ("theme small text size", self.text.small),
            ("theme normal text size", self.text.normal),
            ("theme message text size", self.text.message),
            ("theme small radius", self.radii.small),
            ("theme medium radius", self.radii.medium),
            ("theme large radius", self.radii.large),
            ("theme border width", self.border_width),
            ("theme small line height", self.line_heights.small),
            ("theme message line height", self.line_heights.message),
            ("theme control height", self.control.height),
            ("theme control padding", self.control.padding_x),
            ("theme status dot", self.status_dot),
        ] {
            ensure!(positive(value.as_f32()), "the {what} must be positive");
        }
        let sp = &self.spacing;
        let spacing = [sp.xxs, sp.xs, sp.sm, sp.md, sp.lg, sp.xl, sp.xxl, sp.xxxl];
        ensure!(
            spacing.iter().all(|r| positive(r.0)) && spacing.windows(2).all(|p| p[0].0 < p[1].0),
            "the theme spacing scale must be positive and ascending"
        );
        Ok(())
    }
}

impl LayoutSettings {
    fn validate(&self) -> Result<()> {
        for (what, value) in [
            ("layout header height", self.header_height),
            ("layout sidebar width", self.sidebar.width),
            ("layout sidebar minimum width", self.sidebar.min_width),
            ("layout debug panel width", self.debug_panel.width),
            (
                "layout debug panel minimum width",
                self.debug_panel.min_width,
            ),
            ("layout minimum chat width", self.min_chat_width),
            ("layout divider width", self.divider_width),
            ("layout content maximum width", self.content_max_width),
        ] {
            ensure!(positive(value), "the {what} must be positive");
        }
        for (what, panel) in [("sidebar", self.sidebar), ("debug panel", self.debug_panel)] {
            ensure!(
                panel.min_width <= panel.width,
                "the layout {what} minimum width must not exceed its width"
            );
        }
        Ok(())
    }
}

impl FormattingSettings {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.months.len() == 12 && self.months.iter().all(|m| !m.is_empty()),
            "the formatting months must be 12 non-empty labels, January first"
        );
        ensure!(
            self.short_date.contains("{month}") && self.short_date.contains("{day}"),
            "the formatting short date must contain {{month}} and {{day}}"
        );
        ensure!(!self.clock.is_empty(), "the formatting clock is empty");
        if jiff::fmt::strtime::format(&self.clock, jiff::Timestamp::UNIX_EPOCH).is_err() {
            bail!(
                "the formatting clock {:?} is not a valid format",
                self.clock
            );
        }
        ensure!(
            self.timestamp.contains("{clock}") && self.timestamp.contains("{ago}"),
            "the formatting timestamp must contain {{clock}} and {{ago}}"
        );
        let units = &self.age.units;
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
            self.age.compact_date_after_secs > 0,
            "the formatting compact date age must be positive"
        );
        ensure!(
            self.thousands.group > 0,
            "the formatting thousands group must be positive"
        );
        ensure!(
            self.duration.seconds_from_ms > 0,
            "the formatting duration seconds threshold must be positive"
        );
        ensure!(
            self.duration.millis.contains("{n}") && self.duration.seconds.contains("{n}"),
            "the formatting duration forms must contain {{n}}"
        );
        let countdown = &self.countdown;
        ensure!(
            countdown.minute_secs > 0,
            "the formatting countdown minute must be positive"
        );
        ensure!(
            countdown.minutes.contains("{m}")
                && countdown.minutes.contains("{s}")
                && countdown.seconds.contains("{s}"),
            "the formatting countdown forms must contain {{m}} and {{s}}"
        );
        ensure!(
            self.escaped_char.contains("{hex}"),
            "the formatting escaped character must contain {{hex}}"
        );
        Ok(())
    }
}

/// A binding's chords. `secondary-` and the canonical spelling follow `os`, the system these
/// settings were parsed for, so a hint names the same keys the binding matches.
fn parse_keys(keys: &str, os: OperatingSystem) -> Result<Vec<Keystroke>> {
    let chords = keys
        .split_whitespace()
        .map(|chord| Keystroke::parse_with_os(chord, os))
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("the key binding {keys:?} is invalid"))?;
    ensure!(!chords.is_empty(), "a key binding has no keys");
    Ok(chords)
}

/// A binding's chords as GPUI spells them for `os`, separated by a space.
fn canonical_keys(keys: &str, os: OperatingSystem) -> Result<String> {
    Ok(parse_keys(keys, os)?
        .iter()
        .map(|k| k.unparse(os))
        .collect::<Vec<_>>()
        .join(" "))
}

/// Replace a `{ "macos", "linux" }` value with the side for `os`. An unknown key or a missing
/// side fails here, before the flat settings are read.
fn resolve_dictionary(doc: &mut Value, pointer: &str, os: Os) -> Result<()> {
    let Some(slot) = doc.pointer_mut(pointer) else {
        bail!("desktop settings are missing {pointer}");
    };
    let dictionary = serde_json::from_value::<PerOs<Value>>(slot.take())
        .with_context(|| format!("desktop settings {pointer} must set macos and linux"))?;
    *slot = dictionary.get(os).clone();
    Ok(())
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
            Hsla::from(gpui::rgb(0x0f_10_11))
        );
        assert_eq!(parse_color("#00000000").unwrap(), gpui::transparent_black());
        for bad in ["0f1011", "#0f101", "#0f10111", "#gggggg", ""] {
            assert!(parse_color(bad).is_err(), "{bad}");
        }
    }
}
