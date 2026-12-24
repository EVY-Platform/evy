//! The messages of mine that the GPUI harnesses (`views`, `screenshots`) put in line.

use evy_host::api::WaitingPrompt;

pub(crate) fn waiting(message_id: &str, conversation_id: &str, text: &str) -> WaitingPrompt {
    WaitingPrompt {
        message_id: message_id.into(),
        conversation_id: conversation_id.into(),
        text: text.into(),
    }
}
