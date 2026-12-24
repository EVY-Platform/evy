//! What the composer says when EVY takes no message, or gave one back.

use evy_contracts::runtime_names::RuntimeKind;

use crate::settings::{AppAction, DesktopSettings};

pub(super) const CLOSING: &str = "EVY is closing.";

pub(super) fn switching(verb: &str, who: RuntimeKind) -> String {
    format!("EVY is {verb} {who}. You can send once it's done.")
}

pub(super) fn getting_ready(runtime: RuntimeKind) -> String {
    format!("EVY is getting {runtime} ready. You can send once it's done.")
}

pub(super) fn stopped_working(runtime: RuntimeKind, settings: &DesktopSettings) -> String {
    format!(
        "{runtime} stopped working. Restart it from the debug panel ({}).",
        debug_hint(settings)
    )
}

pub(super) fn not_sent(why: &str) -> String {
    format!("EVY couldn't send that: {why}")
}

pub(super) fn debug_hint(settings: &DesktopSettings) -> String {
    settings
        .shortcut_hint(AppAction::ToggleDebugPanel)
        .unwrap_or_default()
}
