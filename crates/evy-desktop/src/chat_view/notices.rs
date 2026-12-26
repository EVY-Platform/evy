//! What the composer says when EVY takes no message, or gave one back.

use evy_contracts::parts::{Blocked, PartId, PartStatus};
use evy_host::api::{HostSnapshot, PromptRefusal};

use crate::settings::{AppAction, DesktopSettings};

pub(super) const CLOSING: &str = "EVY is closing.";

/// Why EVY takes no message, whether it says so before I send one or after.
pub(super) fn refusal(
    reason: PromptRefusal,
    snapshot: &HostSnapshot,
    settings: &DesktopSettings,
) -> String {
    let until_done = |what: String| format!("EVY is {what}. You can send once it's done.");
    let runtime = snapshot.runtime.kind;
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
        PromptRefusal::NotReady => match held_by(snapshot) {
            Some(part) => until_done(format!("getting {} ready", part.name)),
            None => until_done(format!("getting {runtime} ready")),
        },
        PromptRefusal::RuntimeFailed => {
            let hint = debug_hint(settings);
            match held_by(snapshot).and_then(|part| Some((part.id, part.trouble()?))) {
                // Its reason ends with what I can do.
                Some((PartId::Classifier, trouble)) => format!("{trouble}."),
                Some((_, trouble)) => {
                    format!("{trouble}. Have it checked again from the debug panel ({hint}).")
                }
                None => {
                    format!("{runtime} stopped working. Restart it from the debug panel ({hint}).")
                }
            }
        }
        PromptRefusal::ChatUnreadable => not_sent("it couldn't read this chat."),
        PromptRefusal::NotSaved => not_sent("it couldn't save your message."),
    }
}

/// The first part that holds the work back and is not the agent: the agent has its own words.
fn held_by(snapshot: &HostSnapshot) -> Option<&PartStatus> {
    let (Blocked::Failed { parts } | Blocked::GettingReady { parts }) =
        snapshot.blocked.as_ref()?
    else {
        return None;
    };
    parts.iter().find(|part| part.id.as_agent().is_none())
}

pub(super) fn not_sent(why: &str) -> String {
    format!("EVY couldn't send that: {why}")
}

pub(super) fn debug_hint(settings: &DesktopSettings) -> String {
    settings
        .shortcut_hint(AppAction::ToggleDebugPanel)
        .unwrap_or_default()
}
