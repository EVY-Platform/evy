//! The messages I sent while EVY was working: their rows under the transcript, the mark that takes one
//! back, and the message EVY refused. `HostSnapshot::waiting` says which ones wait.
//!
//! Events and snapshots reach the view apart, so a message can leave that list before the event that
//! says what became of it. The view keeps each message it sent until then.

use evy_host::api::{Command, Commands, PromptRefusal, WaitingPrompt};
use gpui::{Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};

use super::ChatView;
use super::notices::{CLOSING, getting_ready, not_sent, stopped_working, switching};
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
            .filter(|prompt| self.is_sent(&prompt.message_id))
    }

    /// No event told yet what became of the message.
    fn is_sent(&self, message_id: &str) -> bool {
        (self.sent.iter()).any(|sent| sent.message_id == message_id)
    }

    /// Keeps the messages of the snapshot whose text a later event may ask for.
    pub(super) fn keep_waiting(&mut self) {
        for prompt in &self.snapshot.waiting {
            if !self.is_sent(&prompt.message_id) && !self.has_steered(&prompt.message_id) {
                self.sent.push(prompt.clone());
            }
        }
    }

    /// A turn started with `text`: that message has its own reply.
    pub(super) fn forget_sent(&mut self, conversation_id: &str, text: &str) {
        let at = (self.sent.iter())
            .position(|sent| sent.conversation_id == conversation_id && sent.text == text);
        if let Some(at) = at {
            self.sent.remove(at);
        }
    }

    /// The message of a turn that runs, but that no event told of yet: an agent that held the message
    /// may take a while to show something of it.
    pub(super) fn starting_row(&self) -> Option<Row> {
        if (self.active.as_ref()).is_some_and(|reply| reply.failure.is_none()) {
            return None;
        }
        let turn = (self.snapshot.active_turn.as_ref())
            .filter(|turn| !turn.scheduled && !turn.cancelling)
            .filter(|turn| self.open.as_deref() == Some(turn.conversation_id.as_str()))?;
        let waits = |id: &str| (self.snapshot.waiting.iter()).any(|prompt| prompt.message_id == id);
        let sent = self.sent.iter().find(|sent| {
            sent.conversation_id == turn.conversation_id
                && sent.text == turn.user_text
                && !waits(&sent.message_id)
        })?;
        Some(my_row(&sent.message_id, &sent.text, false))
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
        self.sent.retain(|sent| sent.message_id != message_id);
        let draft = self.composer.read(cx).value();
        let text = if draft.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n{draft}")
        };
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.notice = Some(self.refusal_notice(reason));
    }

    fn refusal_notice(&self, reason: PromptRefusal) -> String {
        let runtime = self.snapshot.runtime.kind;
        match reason {
            PromptRefusal::LineFull => {
                "EVY is holding as many messages as it can. Send this one when a reply has finished."
                    .to_owned()
            }
            PromptRefusal::Closing => CLOSING.to_owned(),
            PromptRefusal::Switching { to } => switching("switching to", to),
            PromptRefusal::NotReady => getting_ready(runtime),
            PromptRefusal::RuntimeFailed => stopped_working(runtime, self.settings),
            PromptRefusal::ChatUnreadable => not_sent("it couldn't read this chat."),
            PromptRefusal::NotSaved => not_sent("it couldn't save your message."),
        }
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
