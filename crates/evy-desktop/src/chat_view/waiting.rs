//! The messages I sent while EVY was working: their rows under the transcript, the mark that takes one
//! back, and the message that found the line full. `HostSnapshot::waiting` is the only list of them.

use evy_host::api::{Command, Commands, WaitingPrompt};
use gpui::{Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};

use super::ChatView;
use super::state::Row;
use crate::settings::ThemeSettings;

impl ChatView {
    /// The open chat's waiting messages, the next one to run first.
    pub(super) fn visible_waiting(&self) -> impl Iterator<Item = &WaitingPrompt> {
        self.snapshot
            .waiting
            .iter()
            .filter(|prompt| self.open.as_deref() == Some(prompt.conversation_id.as_str()))
    }

    pub(super) fn waiting_rows(&self) -> impl Iterator<Item = Row> {
        self.visible_waiting().map(|prompt| Row::Mine {
            key: format!("mine-{}", prompt.message_id).into(),
            text: prompt.text.clone().into(),
            scheduled: false,
            waiting: Some(prompt.message_id.clone().into()),
        })
    }

    /// The line was full: `text` goes back in the box, before anything I typed since.
    pub(super) fn take_back(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value();
        let text = if draft.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n{draft}")
        };
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.notice = Some(
            "EVY is holding as many messages as it can. Send this one when a reply has finished."
                .into(),
        );
    }
}

/// What stands under a waiting message.
pub(super) fn waiting_mark(
    t: &ThemeSettings,
    message_id: &SharedString,
    commands: Commands,
) -> impl IntoElement + use<> {
    let id = message_id.to_string();
    h_flex()
        .pt(t.spacing.xs)
        .gap(t.spacing.xs)
        .text_size(t.text.small)
        .text_color(t.palette.muted_foreground)
        .child(div().child("Queued ·"))
        .child(
            Button::new(SharedString::from(format!("withdraw-{message_id}")))
                .text()
                .xsmall()
                .label("Withdraw")
                .on_click(move |_, _, _| {
                    commands.tell(Command::WithdrawWaiting {
                        message_id: id.clone(),
                    });
                }),
        )
}
