//! What EVY says or asks in a conversation: a text, and buttons when there is something to choose.
//!
//! It stays on this computer. A record would go to my other computers, and one of a kind they do not
//! know ends their session with this one.

use serde::{Deserialize, Serialize};

crate::wire_enum! {
    /// What a message is for. It names what checks an answer to it.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum MessageKind {
        /// A part that does not work, and what EVY does about it.
        Fix => "fix",
        /// Whether to repeat an action that may have happened.
        UnsureAction => "unsure_action",
        /// A scheduled run that did not happen.
        MissedRun => "missed_run",
        /// Something I only read, unless it has a button.
        Notice => "notice",
    }
}

crate::wire_enum! {
    /// A page of the app a button can open.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum SettingsPage {
        Tools => "tools",
        /// Its form to choose another address and model.
        Model => "model",
    }
}

/// The answer to the message of a fix that ends it.
pub const STOP_FIX: &str = "stop";

/// The subject of the message about all that EVY installs on a computer it is new to.
pub const FIRST_START: &str = "first_start";

/// Why EVY does not go on with an install or a fix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HoldReason {
    /// I pressed Stop.
    Stopped,
    /// I closed the password prompt.
    ClosedPrompt,
    /// Nothing here can ask for an administrator's password, so I have to run `command` myself.
    NoAdministrator { command: String },
    /// A download failed.
    Network,
}

impl HoldReason {
    /// It is my decision, or needs me: only I end it, also after EVY starts again.
    pub fn lasts(&self) -> bool {
        *self != HoldReason::Network
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageButton {
    /// Named by an answer. Unique in its message.
    pub choice: String,
    pub label: String,
    /// The button opens this page and answers nothing.
    pub opens: Option<SettingsPage>,
}

impl MessageButton {
    /// A button that answers `choice`.
    pub fn answer(choice: &str, label: &str) -> MessageButton {
        MessageButton {
            choice: choice.to_owned(),
            label: label.to_owned(),
            opens: None,
        }
    }

    /// A button that opens `page`.
    pub fn open(page: SettingsPage, label: &str) -> MessageButton {
        MessageButton {
            choice: page.as_str().to_owned(),
            label: label.to_owned(),
            opens: Some(page),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvyMessage {
    pub id: String,
    /// Goes up when what a button would act on changes. An answer names the one it was drawn for.
    pub revision: u64,
    pub conversation_id: String,
    pub created_at_ms: i64,
    pub kind: MessageKind,
    /// What it is about, e.g. a schedule version. At most one message of a kind and subject is open.
    pub subject: String,
    pub text: String,
    /// What is done now, in one line.
    pub progress: Option<String>,
    pub buttons: Vec<MessageButton>,
    /// The raw error, to copy.
    pub details: Option<String>,
    /// A button can still be pressed, or what it tells of goes on.
    pub open: bool,
}

impl EvyMessage {
    /// Whether `choice` is an answer it waits for.
    pub fn takes(&self, choice: &str) -> bool {
        self.open && (self.answers()).any(|button| button.choice == choice)
    }

    /// Whether it waits for me, and not for work that goes on meanwhile.
    pub fn asks(&self) -> bool {
        self.open && self.progress.is_none() && self.answers().next().is_some()
    }

    /// What EVY does now to fix what does not work.
    pub fn fixing(&self) -> Option<&str> {
        let fixes = self.open && self.kind == MessageKind::Fix;
        self.progress.as_deref().filter(|_| fixes)
    }

    fn answers(&self) -> impl Iterator<Item = &MessageButton> {
        self.buttons.iter().filter(|button| button.opens.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_that_opens_a_page_is_no_answer() {
        let mut message = EvyMessage {
            id: "m".to_owned(),
            revision: 1,
            conversation_id: "chat".to_owned(),
            created_at_ms: 1,
            kind: MessageKind::Fix,
            subject: "part".to_owned(),
            text: "It does not work.".to_owned(),
            progress: None,
            buttons: vec![MessageButton::open(SettingsPage::Tools, "Open Tools")],
            details: None,
            open: true,
        };
        assert!(!message.takes("tools") && !message.asks());
        message
            .buttons
            .push(MessageButton::answer("again", "Try again"));
        assert!(message.takes("again") && !message.takes("tools") && message.asks());
        // While work goes on it takes a Stop, and does not wait for me.
        message.progress = Some("Installing".to_owned());
        assert!(message.takes("again") && !message.asks());
        message.open = false;
        assert!(!message.takes("again") && !message.asks());
    }
}
