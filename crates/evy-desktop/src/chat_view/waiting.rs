//! The messages I sent while EVY was working: their rows under the transcript, the mark that takes one
//! back, and the message EVY refused. `HostSnapshot::waiting` says which ones wait.
//!
//! Events and snapshots reach the view apart, so a message can leave that list before the event that
//! says what became of it, or stay in it after. The view keeps the ids those events told of.

use evy_host::api::{Command, Commands, PromptRefusal, WaitingPrompt};
use gpui::{Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};

use super::ChatView;
use super::reply::my_row;
use super::state::Row;
use crate::settings::ThemeSettings;

impl ChatView {
    /// The open chat's waiting messages, the next one to run first.
    pub(super) fn visible_waiting(&self) -> impl Iterator<Item = &WaitingPrompt> {
        self.snapshot
            .waiting
            .iter()
            .filter(|prompt| self.open.as_deref() == Some(prompt.conversation_id.as_str()))
            .filter(|prompt| !self.told.contains(&prompt.message_id))
    }

    /// The message of a turn that runs, but that no event told of yet.
    pub(super) fn starting_row(&self) -> Option<Row> {
        let turn = (self.snapshot.active_turn.as_ref())
            .filter(|turn| !turn.cancelling)
            .filter(|turn| self.open.as_deref() == Some(turn.conversation_id.as_str()))?;
        let message_id = (turn.message_id.as_ref()).filter(|id| !self.told.contains(*id))?;
        Some(my_row(message_id, &turn.user_text, false))
    }

    pub(super) fn waiting_rows(&self) -> impl Iterator<Item = Row> {
        self.visible_waiting().map(|prompt| Row::Mine {
            key: format!("mine-{}", prompt.message_id).into(),
            text: prompt.text.clone().into(),
            scheduled: false,
            waiting: Some(prompt.message_id.clone().into()),
        })
    }

    /// EVY refused a message: `text` goes back in the box, before anything I typed since.
    pub(super) fn take_back(
        &mut self,
        message_id: &str,
        text: &str,
        reason: PromptRefusal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.told.insert(message_id.to_owned());
        let draft = self.composer.read(cx).value();
        let text = if draft.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n{draft}")
        };
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.notice = Some(self.refusal(reason));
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
