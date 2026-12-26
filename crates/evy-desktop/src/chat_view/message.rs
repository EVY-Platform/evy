//! What EVY says in the open chat: which messages the chat holds, and how one is drawn.

use evy_contracts::messages::EvyMessage;
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::v_flex;

use super::ChatView;
use super::state::Row;
use crate::settings::ThemeSettings;

impl ChatView {
    /// EVY wrote `message`, or changed it. A read in flight may be from before that, so the chat is
    /// asked for again.
    pub(super) fn message_changed(&mut self, message: &EvyMessage, cx: &mut Context<Self>) {
        if self.open.as_deref() != Some(message.conversation_id.as_str()) {
            return;
        }
        let place = |m: &EvyMessage| (m.created_at_ms, m.id.clone());
        self.messages.retain(|m| m.id != message.id);
        let at = (self.messages).partition_point(|m| place(m) < place(message));
        self.messages.insert(at, message.clone());
        self.refresh(cx);
        self.rebuild_rows(cx);
    }
}

/// The rows of `blocks`, each with the time it began, in their own order, and of `messages`, oldest
/// first: each message is above the first block that began after it.
pub(super) fn by_time(blocks: Vec<(i64, Vec<Row>)>, messages: &[EvyMessage]) -> Vec<Row> {
    let mut messages = messages.iter().cloned().peekable();
    let mut rows = Vec::new();
    for (began, block) in blocks {
        while let Some(message) = messages.next_if(|m| m.created_at_ms < began) {
            rows.push(Row::Message(message));
        }
        rows.extend(block);
    }
    rows.extend(messages.map(Row::Message));
    rows
}

pub(super) fn message_card(t: &ThemeSettings, message: EvyMessage) -> impl IntoElement + use<> {
    let id = message.id;
    v_flex()
        .id(SharedString::from(format!("message-{id}")))
        .test_support()
        .block_mouse_except_scroll()
        .w_full()
        .mt(t.spacing.xl)
        .p(t.spacing.lg)
        .rounded(t.radii.medium)
        .bg(t.palette.panel)
        .border(t.border_width)
        .border_color(t.palette.border)
        .gap(t.spacing.md)
        .text_size(t.text.normal)
        .text_color(t.palette.foreground)
        .child(SelectableText::new(
            SharedString::from(format!("message-text-{id}")),
            message.text,
        ))
}
