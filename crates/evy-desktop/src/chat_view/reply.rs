//! The replies the host has not saved: the one in progress, the ones that ended without being saved,
//! and the messages of mine that a running turn took ([`Event::PromptSteered`]).
//!
//! A saved turn says when it took a message, not where its reply stood. This view knows where for the
//! turns it saw run, so those keep my messages in place after they are saved.
//!
//! [`Event::PromptSteered`]: evy_host::api::Event::PromptSteered

use std::iter;

use evy_contracts::record::SteeringMessage;
use evy_host::api::{ConversationTurn, ToolView};
use gpui::{Context, SharedString};

use super::ChatView;
use super::state::{ActiveReply, Cut, EndedReply, Row, Steered};

/// What a reply has between two of my messages.
struct Part {
    key: SharedString,
    text: SharedString,
    tools: Vec<ToolView>,
    /// The reply has another part below.
    carries_on: bool,
}

impl ChatView {
    /// A turn started. A reply that ended without being saved stays above the turn that follows it.
    pub(super) fn start_reply(&mut self, next: ActiveReply, cx: &mut Context<Self>) {
        if let Some(reply) = self.active.take_if(|reply| reply.failure.is_some()) {
            for ended in &mut self.ended {
                ended.before.take_if(|turn| *turn == reply.turn_id);
            }
            self.ended.push(EndedReply {
                reply,
                before: None,
            });
        }
        for ended in &mut self.ended {
            if ended.reply.conversation_id == next.conversation_id {
                ended.before.get_or_insert_with(|| next.turn_id.clone());
            }
        }
        self.forget_sent(&next.conversation_id, &next.user_text);
        let shown = self.open.as_deref() == Some(next.conversation_id.as_str());
        self.active = Some(next);
        if shown {
            self.refresh(cx);
        }
        self.rebuild_rows(cx);
    }

    /// I leave the chat `id`: what failed there was shown, and is saved nowhere.
    pub(super) fn drop_failed(&mut self, id: &str) {
        self.active
            .take_if(|reply| reply.failure.is_some() && reply.conversation_id == id);
        self.ended.retain(|ended| ended.reply.conversation_id != id);
    }

    /// I send another message in the open chat: the failed reply at its end goes, with those that
    /// failed right before it.
    pub(super) fn drop_last_failed(&mut self) {
        let failed = (self.visible_active()).is_some_and(|reply| reply.failure.is_some());
        if failed && let Some(reply) = self.active.take() {
            self.ended
                .retain(|ended| ended.before.as_ref() != Some(&reply.turn_id));
        }
    }

    /// The turn `turn_id` took a message of mine, where its reply stands now. One that has ended took
    /// it at its end.
    pub(super) fn steered(&mut self, message_id: &str, turn_id: &str, cx: &mut Context<Self>) {
        let Some(at) = (self.sent.iter()).position(|prompt| prompt.message_id == message_id) else {
            return;
        };
        let prompt = self.sent.remove(at);
        let running = self
            .active
            .as_ref()
            .filter(|reply| reply.turn_id == turn_id);
        self.steered.push(Steered {
            message_id: prompt.message_id,
            turn_id: turn_id.to_owned(),
            text: prompt.text,
            at: running.map_or(Cut::END, |reply| Cut {
                text: reply.text.len(),
                tools: reply.tools.len(),
            }),
        });
        self.rebuild_rows(cx);
    }

    pub(super) fn has_steered(&self, message_id: &str) -> bool {
        (self.steered.iter()).any(|message| message.message_id == message_id)
    }

    /// The rows of the open chat's ended replies whose next turn `follows` accepts.
    fn ended_rows<'a>(
        &'a self,
        follows: impl Fn(Option<&str>) -> bool + 'a,
    ) -> impl Iterator<Item = Row> + 'a {
        self.ended
            .iter()
            .filter(move |ended| {
                self.open.as_deref() == Some(ended.reply.conversation_id.as_str())
                    && follows(ended.before.as_deref())
            })
            .flat_map(|ended| self.unsaved_rows(&ended.reply))
    }

    /// The saved and pending turns, each under the replies that ended right before it, then the
    /// other replies that ended.
    pub(super) fn turns_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let turns = (self.turns.iter())
            .map(|turn| (turn, self.host_label(&turn.origin)))
            .chain(self.pending.iter().map(|turn| (turn, None)));
        for (turn, from) in turns {
            rows.extend(self.ended_rows(|before| before == Some(turn.id.as_str())));
            rows.extend(self.saved_rows_of(turn, from.as_ref()));
        }
        rows.extend(self.ended_rows(|before| {
            !(self.turns.iter().chain(&self.pending)).any(|turn| before == Some(turn.id.as_str()))
        }));
        rows
    }

    /// A saved (or pending) turn's rows: my message and the reply, `from` another host if set.
    fn saved_rows_of(&self, t: &ConversationTurn, from: Option<&SharedString>) -> Vec<Row> {
        let mut rows = vec![my_row(&t.id, &t.user_text, t.scheduled)];
        let empty = t.assistant_text.is_empty() && t.tool_activity.is_empty();
        let reply = (t.assistant_text.as_str(), t.tool_activity.as_slice());
        rows.extend(
            self.reply_rows(&t.id, reply, &t.steering, empty, |part| Row::Reply {
                key: part.key,
                text: part.text,
                runtime: t.runtime,
                from: from.cloned(),
                tools: part.tools,
                carries_on: part.carries_on,
            }),
        );
        rows
    }

    /// The rows of a reply that is not saved: my message, the text so far and why it ended.
    pub(super) fn unsaved_rows(&self, reply: &ActiveReply) -> Vec<Row> {
        let mut rows = vec![my_row(&reply.turn_id, &reply.user_text, reply.scheduled)];
        let replying = reply.failure.is_none();
        let content = (reply.text.as_str(), reply.tools.as_slice());
        rows.extend(
            self.reply_rows(&reply.turn_id, content, &[], replying, |part| {
                Row::Streaming {
                    key: part.key,
                    text: part.text,
                    runtime: reply.runtime,
                    thinking: reply.thinking,
                    replying,
                    tools: part.tools,
                    carries_on: part.carries_on,
                }
            }),
        );
        if let Some((error, cancelled)) = &reply.failure {
            rows.push(Row::Notice {
                text: if *cancelled {
                    "I stopped this reply.".into()
                } else {
                    format!("EVY couldn't finish this reply: {error}").into()
                },
                error: !cancelled,
            });
        }
        rows
    }

    /// A reply cut where its turn took a message of mine, with the messages between the parts.
    /// Without a known place, the `saved` messages come first. `last` keeps the last part when there
    /// is nothing in it.
    fn reply_rows(
        &self,
        turn_id: &str,
        (text, tools): (&str, &[ToolView]),
        saved: &[SteeringMessage],
        last: bool,
        row: impl Fn(Part) -> Row,
    ) -> Vec<Row> {
        let taken: Vec<&Steered> = (self.steered.iter())
            .filter(|message| message.turn_id == turn_id)
            .collect();
        let mut rows = Vec::new();
        if taken.is_empty() {
            let messages = saved.iter().enumerate();
            rows.extend(messages.map(|(n, m)| my_row(&format!("{turn_id}-{n}"), &m.text, false)));
        }

        let mut parts = Vec::new();
        let mut from = Cut::START;
        let mut rest = text;
        for (n, to) in (taken.iter().map(|message| message.at))
            .chain(iter::once(Cut::END))
            .enumerate()
        {
            let to = Cut {
                text: text.floor_char_boundary(to.text),
                tools: to.tools.min(tools.len()),
            };
            let (mut piece, below) = rest.split_at(to.text - from.text);
            rest = below;
            if from.text > 0 {
                piece = piece.trim_start();
            }
            if !rest.is_empty() {
                piece = piece.trim_end();
            }
            let tools = &tools[from.tools..to.tools];
            let kept = (last && n == taken.len()) || !piece.is_empty() || !tools.is_empty();
            parts.push(kept.then(|| Part {
                key: format!("reply-{turn_id}-{n}").into(),
                text: piece.to_owned().into(),
                tools: tools.to_vec(),
                carries_on: true,
            }));
            from = to;
        }
        if let Some(end) = parts.iter_mut().rev().flatten().next() {
            end.carries_on = false;
        }

        let mut messages = taken.into_iter();
        for part in parts {
            rows.extend(part.map(&row));
            rows.extend((messages.next()).map(|m| my_row(&m.message_id, &m.text, false)));
        }
        rows
    }
}

/// A message of mine that waits for nothing. `id` is its own, or its turn's.
pub(super) fn my_row(id: &str, text: &str, scheduled: bool) -> Row {
    Row::Mine {
        key: format!("mine-{id}").into(),
        text: text.to_owned().into(),
        scheduled,
        waiting: None,
    }
}
