//! What the composer says when EVY takes no message, or gave one back.

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::PromptRefusal;

use crate::settings::{AppAction, DesktopSettings};

pub(super) const CLOSING: &str = "EVY is closing.";

/// Why EVY takes no message, whether it says so before I send one or after. `runtime` is the one it
/// runs.
pub(super) fn refusal(
    reason: PromptRefusal,
    runtime: RuntimeKind,
    settings: &DesktopSettings,
) -> String {
    let until_done = |what: String| format!("EVY is {what}. You can send once it's done.");
    match reason {
        PromptRefusal::LineFull => {
            "EVY is holding as many messages as it can. Send this one when a reply has finished."
                .to_owned()
        }
        PromptRefusal::TooLong => {
            "This message is too long for EVY to check. EVY didn't send it to \
             the agent. My message is back in the box."
                .to_owned()
        }
        PromptRefusal::Closing => CLOSING.to_owned(),
        PromptRefusal::Switching { to } => until_done(format!("switching to {to}")),
        PromptRefusal::SwitchingBack { to } => until_done(format!("going back to {to}")),
        PromptRefusal::Updating => until_done("updating its tools".to_owned()),
        PromptRefusal::NotReady => until_done(format!("getting {runtime} ready")),
        PromptRefusal::RuntimeFailed => format!(
            "{runtime} stopped working. Restart it from the debug panel ({}).",
            debug_hint(settings)
        ),
        PromptRefusal::ChatUnreadable => not_sent("it couldn't read this chat."),
        PromptRefusal::NotSaved => not_sent("it couldn't save your message."),
    }
}

pub(super) fn not_sent(why: &str) -> String {
    format!("EVY couldn't send that: {why}")
}

pub(super) fn debug_hint(settings: &DesktopSettings) -> String {
    settings
        .shortcut_hint(AppAction::ToggleDebugPanel)
        .unwrap_or_default()
}
