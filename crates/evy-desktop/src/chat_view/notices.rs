//! What the composer says when EVY gave a message back, or a part it needs does not work.

use evy_contracts::fill;
use evy_contracts::parts::{Blocked, PartId, REPAIR_TEXT};
use evy_host::api::{HostSnapshot, PromptRefusal};

use crate::format::thousands;
use crate::settings::{AppAction, DesktopSettings};

pub(super) const CLOSING: &str = "EVY is closing.";

/// Why the box has a message back.
pub(super) fn refusal(reason: PromptRefusal) -> String {
    let texts = &REPAIR_TEXT.not_taken;
    let up_to = |text, limit: usize| fill(text, &[("limit", &thousands(limit as u64))]);
    match reason {
        PromptRefusal::TooLong { limit } => up_to(&texts.too_long, limit),
        PromptRefusal::LineFull { limit } => up_to(&texts.line_full, limit),
        PromptRefusal::NotSaved => texts.not_saved.clone(),
    }
}

/// What does not work and what I can do about it, while that holds my messages back. `told`: the chat
/// on screen says the first already, so only the second is left to say, if anything.
pub(super) fn trouble(
    snapshot: &HostSnapshot,
    settings: &DesktopSettings,
    told: bool,
) -> Option<String> {
    let Some(Blocked::Failed { parts }) = &snapshot.blocked else {
        return None;
    };
    let hint = debug_hint(settings);
    // The agent has its own words.
    let other = parts.iter().find(|part| part.id.as_agent().is_none());
    let (what, to_do) = match other.and_then(|part| Some((part.id, part.trouble()?))) {
        // Its reason ends with what I can do.
        Some((PartId::Classifier, trouble)) => (trouble, None),
        Some((_, trouble)) => (trouble, Some("Have it checked again")),
        None => {
            let runtime = snapshot.runtime.kind;
            (format!("{runtime} stopped working"), Some("Restart it"))
        }
    };
    let to_do = to_do.map(|to_do| format!("{to_do} from the debug panel ({hint})."));
    if told {
        return to_do;
    }
    Some(match to_do {
        Some(to_do) => format!("{what}. {to_do}"),
        None => format!("{what}."),
    })
}

pub(super) fn not_sent(why: &str) -> String {
    format!("EVY couldn't send that: {why}")
}

pub(super) fn debug_hint(settings: &DesktopSettings) -> String {
    settings
        .shortcut_hint(AppAction::ToggleDebugPanel)
        .unwrap_or_default()
}
