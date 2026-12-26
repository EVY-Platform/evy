//! The messages I sent while EVY was working: their rows under the transcript, the mark that takes one
//! back, and the message EVY refused. `HostSnapshot::waiting` says which ones wait.
//!
//! Events and snapshots reach the view apart, so a message can leave that list before the event that
//! says what became of it, or stay in it after. The view keeps the ids those events told of.

use std::iter;

use evy_contracts::parts::{Blocked, REPAIR_TEXT};
use evy_contracts::runtime_names::Feature;
use evy_host::api::{Command, HostSnapshot, WaitingPrompt};
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};

use super::reply::my_row;
use super::state::{Row, Waiting};
use super::{ChatEvent, ChatView};
use crate::composer;
use crate::drafts::{self, KeptBox};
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
            .filter(|turn| self.open.as_deref() == Some(turn.conversation_id.as_str()))?;
        let message_id = (turn.message_id.as_ref()).filter(|id| !self.told.contains(*id))?;
        Some(my_row(message_id, &turn.user_text, false, None))
    }

    pub(super) fn waiting_rows(&self) -> impl Iterator<Item = Row> {
        let mark = SharedString::from(self.waits_for());
        // The first row says it for all of them.
        let notes = iter::once(self.cannot_steer_note()).chain(iter::repeat(None));
        self.visible_waiting()
            .zip(notes)
            .map(move |(prompt, note)| {
                let id = prompt.message_id.as_str();
                let waiting = Waiting {
                    message_id: id.to_owned().into(),
                    mark: mark.clone(),
                    note,
                };
                my_row(id, &prompt.text, false, Some(waiting))
            })
    }

    /// What a waiting message waits for: the task in hand, whatever else holds it back too.
    fn waits_for(&self) -> String {
        let idle = self.snapshot.active_turn.is_none();
        let blocked = self.snapshot.blocked.as_ref().filter(|_| idle);
        blocked.map_or_else(|| REPAIR_TEXT.waiting.queued.clone(), Blocked::waiting)
    }

    /// What a waiting message's mark says when the open chat's task is mine and its runtime takes no
    /// message while it runs.
    fn cannot_steer_note(&self) -> Option<SharedString> {
        let turn = self.snapshot.active_turn.as_ref()?;
        let mine = self.open.as_deref() == Some(turn.conversation_id.as_str()) && !turn.scheduled;
        (mine && !self.snapshot.has(turn.runtime, Feature::Steering))
            .then(|| format!("{} can't be corrected mid-task", turn.runtime).into())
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

    /// I take a waiting message back. It can still start, if EVY starts it before it hears that.
    fn withdraw(&mut self, message_id: &str) {
        self.commands.tell(Command::WithdrawWaiting {
            message_id: message_id.to_owned(),
        });
    }

    /// `text` is in the box of `chat` again, before anything I typed since, for the reason `notice`.
    pub(super) fn put_back(
        &mut self,
        chat: &str,
        text: &str,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.as_deref() != Some(chat) {
            let chat = Some(chat.to_owned());
            let text = self.boxes.put_before(chat.clone(), text, notice);
            return cx.emit(ChatEvent::BoxKept { chat, text });
        }
        let draft = self.composer.read(cx).value();
        let text = drafts::join([text, &draft]);
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.notice = notice.or(self.notice.take());
        // The box does not report a text it was given.
        cx.emit(ChatEvent::BoxChanged);
    }

    /// The chat `left` is not open any more: the box has what the open one's had.
    pub(super) fn change_box(
        &mut self,
        left: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer.read(cx).value().to_string();
        let KeptBox { text: next, notice } = self.boxes.take(self.open.as_ref());
        composer::set_text(&self.composer, next, window, cx);
        self.notice = notice.or(self.notice.take());
        let kept = KeptBox {
            text: text.clone(),
            notice: None,
        };
        self.boxes.put(left.clone(), kept);
        cx.emit(ChatEvent::BoxKept { chat: left, text });
    }
}

/// What stands under a waiting message.
pub(super) fn waiting_mark(
    t: &ThemeSettings,
    waiting: Waiting,
    view: WeakEntity<ChatView>,
) -> impl IntoElement + use<> {
    let Waiting {
        message_id,
        mark,
        note,
    } = waiting;
    let id = message_id.to_string();
    h_flex()
        .pt(t.spacing.xs)
        .gap(t.spacing.xs)
        .text_size(t.text.small)
        .text_color(t.palette.muted_foreground)
        .child(
            div()
                .id(SharedString::from(format!("waits-{message_id}")))
                .test_support()
                .aria_label(mark.clone())
                .child(format!("{mark} ·")),
        )
        .children(note.map(|note| {
            div()
                .id(SharedString::from(format!("cannot-steer-{message_id}")))
                .test_support()
                .child(format!("{note} ·"))
        }))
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
