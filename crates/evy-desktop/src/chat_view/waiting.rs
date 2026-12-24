//! The messages I sent while EVY was working: their rows under the transcript, the mark that takes one
//! back, and the message EVY refused. `HostSnapshot::waiting` says which ones wait.
//!
//! Events and snapshots reach the view apart, so a message can leave that list before the event that
//! says what became of it, or stay in it after. The view keeps the ids those events told of.

use evy_host::api::{Command, HostSnapshot, PromptRefusal, WaitingPrompt};
use gpui::{
    Context, IntoElement, ParentElement as _, SharedString, Styled as _, WeakEntity, Window, div,
};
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
        Some(my_row(message_id, &turn.user_text, false, None))
    }

    pub(super) fn waiting_rows(&self) -> impl Iterator<Item = Row> {
        self.visible_waiting().map(|prompt| {
            let id = prompt.message_id.as_str();
            my_row(id, &prompt.text, false, Some(id))
        })
    }

    /// Takes the next snapshot. An id in `told` is done with once a snapshot is without its message
    /// and the reply in progress is not to it: a message never comes back, and a snapshot that comes
    /// after an event is at most as old as the one before that event.
    pub(super) fn follow_line(&mut self, snapshot: HostSnapshot) {
        self.snapshot = snapshot;
        let running = (self.snapshot.active_turn.as_ref()).and_then(|t| t.message_id.as_ref());
        let replying = (self.active.as_ref()).and_then(|reply| reply.message_id.as_ref());
        let waiting = &self.snapshot.waiting;
        self.told.retain(|id| {
            [running, replying].contains(&Some(id))
                || waiting.iter().any(|prompt| prompt.message_id == *id)
        });
    }

    /// I take a waiting message back. The agent may have it already, and then it can still start.
    fn withdraw(&mut self, message_id: &str) {
        self.withdrawn.insert(message_id.to_owned());
        self.commands.tell(Command::WithdrawWaiting {
            message_id: message_id.to_owned(),
        });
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
    view: WeakEntity<ChatView>,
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
                .on_click(move |_, _, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, _| view.withdraw(&id));
                    }
                }),
        )
}
