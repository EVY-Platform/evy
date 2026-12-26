//! What EVY says in the open chat: which messages the chat holds, how one is drawn
//! and what its buttons do.

use evy_contracts::messages::EvyMessage;
use evy_contracts::parts::REPAIR_TEXT;
use evy_host::api::Command;
use gpui::{
    ClipboardItem, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, WeakEntity, div, prelude::FluentBuilder as _,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};

use super::state::Row;
use super::{ChatEvent, ChatView};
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

/// The rows of `blocks`, each with the time it began, in their own order, and of the `messages`,
/// oldest first, that came before one began: each is above the first such block. Also how many
/// messages that is: the others came after every block began.
pub(super) fn by_time(blocks: Vec<(i64, Vec<Row>)>, messages: &[EvyMessage]) -> (Vec<Row>, usize) {
    let mut later = messages.iter().peekable();
    let mut rows = Vec::new();
    for (began, block) in blocks {
        while let Some(message) = later.next_if(|m| m.created_at_ms < began) {
            rows.push(Row::Message(message.clone()));
        }
        rows.extend(block);
    }
    (rows, messages.len() - later.len())
}

/// `answers`: EVY takes an answer now.
pub(super) fn message_card(
    t: &ThemeSettings,
    message: EvyMessage,
    answers: bool,
    view: &WeakEntity<ChatView>,
) -> impl IntoElement + use<> {
    let buttons = message.open.then(|| buttons(t, &message, answers, view));
    let EvyMessage {
        id, text, progress, ..
    } = message;
    let progress = progress.map(|line| {
        div()
            .id(SharedString::from(format!("message-{id}-progress")))
            .test_support()
            .text_size(t.text.small)
            .text_color(t.palette.muted_foreground)
            .child(line)
    });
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
            text,
        ))
        .children(progress)
        .children(buttons)
}

/// The buttons of an open `message`. The first is the one it proposes, unless EVY is at work: then it
/// ends that.
fn buttons(
    t: &ThemeSettings,
    message: &EvyMessage,
    answers: bool,
    view: &WeakEntity<ChatView>,
) -> impl IntoElement + use<> {
    let id = |choice: &str| SharedString::from(format!("message-{}-{choice}", message.id));
    let at_work = message.progress.is_some();
    let chosen = message.buttons.iter().enumerate().map(|(n, shown)| {
        let button = (Button::new(id(&shown.choice)).small())
            .label(shown.label.clone())
            .when(n == 0 && !at_work, ButtonVariants::primary);
        let view = view.clone();
        if let Some(page) = shown.opens {
            return button.on_click(move |_, _, cx| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |_, cx| cx.emit(ChatEvent::OpenSettings(page)));
                }
            });
        }
        let answer = Command::AnswerMessage {
            message: message.id.clone(),
            revision: message.revision,
            choice: shown.choice.clone(),
        };
        button.disabled(!answers).on_click(move |_, _, cx| {
            if let Some(view) = view.upgrade() {
                view.read(cx).commands.tell(answer.clone());
            }
        })
    });
    let copy = message.details.clone().map(|details| {
        Button::new(id("copy"))
            .small()
            .label(REPAIR_TEXT.messages.copy_details.as_str())
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(details.clone()));
            })
    });
    h_flex().gap(t.spacing.md).children(chosen).children(copy)
}
