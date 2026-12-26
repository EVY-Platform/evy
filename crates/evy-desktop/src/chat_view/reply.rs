//! The replies the host has not saved: the one in progress and the ones that ended without being
//! saved. And the rows of every reply, cut where its turn took a message of mine.

use evy_contracts::record::SteeringMessage;
use evy_host::api::{ConversationTurn, ToolView};
use gpui::{Context, SharedString};

use super::state::{ActiveReply, EndedReply, Row, Waiting};
use super::{ChatEvent, ChatView};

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
        for ended in &mut self.ended {
            if ended.reply.conversation_id == next.conversation_id {
                ended.before.get_or_insert_with(|| next.turn_id.clone());
            }
        }
        self.told.extend(next.message_id.clone());
        let shown = self.open.as_deref() == Some(next.conversation_id.as_str());
        self.active = Some(next);
        if shown {
            self.refresh(cx);
        }
        self.rebuild_rows(cx);
    }

    /// The reply in progress ended without being saved. It stays in the chat.
    pub(super) fn end_reply(&mut self, error: String, cancelled: bool, said: bool) {
        let Some(reply) = self.active.take() else {
            return;
        };
        // Its turn is not saved, so no reply that ended has its place above it.
        for ended in &mut self.ended {
            ended.before.take_if(|turn| *turn == reply.turn_id);
        }
        self.ended.push(EndedReply {
            reply,
            error,
            cancelled,
            said,
            before: None,
        });
    }

    /// I leave the chat `id`: what failed there was shown, and is saved nowhere.
    pub(super) fn drop_failed(&mut self, id: &str) {
        self.ended.retain(|ended| ended.reply.conversation_id != id);
    }

    /// I send another message in the open chat: the failed replies at its end go.
    pub(super) fn drop_last_failed(&mut self) {
        let open = self.open.as_deref();
        self.ended.retain(|ended| {
            ended.before.is_some() || open != Some(ended.reply.conversation_id.as_str())
        });
    }

    /// The running turn `turn_id` took a message of mine.
    pub(super) fn steered(
        &mut self,
        message_id: &str,
        turn_id: &str,
        message: &SteeringMessage,
        cx: &mut Context<Self>,
    ) {
        self.told.insert(message_id.to_owned());
        cx.emit(ChatEvent::Answered(message_id.to_owned()));
        if let Some(reply) = (self.active.as_mut()).filter(|reply| reply.turn_id == turn_id) {
            reply.steering.push(message.clone());
        }
        self.rebuild_rows(cx);
    }

    /// The open chat's replies that ended without being saved, oldest first.
    pub(super) fn visible_ended(&self) -> impl DoubleEndedIterator<Item = &EndedReply> {
        self.ended
            .iter()
            .filter(|ended| self.open.as_deref() == Some(ended.reply.conversation_id.as_str()))
    }

    /// The open chat's ended replies whose next turn `follows` accepts, as [`Self::blocks`] has them.
    fn ended_blocks<'a>(
        &'a self,
        follows: impl Fn(Option<&str>) -> bool + 'a,
    ) -> impl Iterator<Item = (i64, Vec<Row>)> + 'a {
        self.visible_ended()
            .filter(move |ended| follows(ended.before.as_deref()))
            .map(|ended| (ended.reply.started_at_ms, ended_reply_rows(ended)))
    }

    /// The rows of each turn, with when it began: the saved and pending ones, each under the replies
    /// that ended right before it, then the other replies that ended and the one in progress.
    pub(super) fn blocks(&self) -> Vec<(i64, Vec<Row>)> {
        let mut blocks = Vec::new();
        let turns = (self.turns.iter())
            .map(|turn| (turn, self.host_label(&turn.origin)))
            .chain(self.pending.iter().map(|turn| (turn, None)));
        for (turn, from) in turns {
            blocks.extend(self.ended_blocks(|before| before == Some(turn.id.as_str())));
            blocks.push((turn.started_at_ms, self.saved_rows_of(turn, from.as_ref())));
        }
        blocks.extend(self.ended_blocks(|before| {
            !(self.turns.iter().chain(&self.pending)).any(|turn| before == Some(turn.id.as_str()))
        }));
        let active = self.visible_active();
        blocks.extend(active.map(|reply| (reply.started_at_ms, unsaved_rows(reply, true))));
        blocks
    }

    /// A saved (or pending) turn's rows: my message and the reply, `from` another host if set.
    fn saved_rows_of(&self, t: &ConversationTurn, from: Option<&SharedString>) -> Vec<Row> {
        let mut rows = vec![my_row(&t.id, &t.user_text, t.scheduled, None)];
        let empty = t.assistant_text.is_empty() && t.tool_activity.is_empty();
        let reply = (t.assistant_text.as_str(), t.tool_activity.as_slice());
        rows.extend(reply_rows(&t.id, reply, &t.steering, empty, |part| {
            Row::Reply {
                key: part.key,
                text: part.text,
                runtime: t.runtime,
                from: from.cloned(),
                tools: part.tools,
                carries_on: part.carries_on,
            }
        }));
        rows
    }
}

/// The rows of a reply that ended without being saved, and why it did unless a message says so.
fn ended_reply_rows(ended: &EndedReply) -> Vec<Row> {
    let mut rows = unsaved_rows(&ended.reply, false);
    if ended.said {
        return rows;
    }
    rows.push(Row::Notice {
        text: if ended.cancelled {
            "I stopped this reply.".into()
        } else {
            format!("EVY couldn't finish this reply: {}", ended.error).into()
        },
        error: !ended.cancelled,
    });
    rows
}

/// The rows of a reply that is not saved: my message and the text so far. `replying` while it is in
/// progress.
fn unsaved_rows(reply: &ActiveReply, replying: bool) -> Vec<Row> {
    let mut rows = vec![my_row(
        &reply.turn_id,
        &reply.user_text,
        reply.scheduled,
        None,
    )];
    let content = (reply.text.as_str(), reply.tools.as_slice());
    rows.extend(reply_rows(
        &reply.turn_id,
        content,
        &reply.steering,
        replying,
        |part| Row::Streaming {
            key: part.key,
            text: part.text,
            runtime: reply.runtime,
            thinking: reply.thinking,
            replying,
            tools: part.tools,
            carries_on: part.carries_on,
        },
    ));
    rows
}

/// A reply cut where its turn took a message of mine, with the messages between the parts. `last`
/// keeps the last part when there is nothing in it.
fn reply_rows(
    turn_id: &str,
    (text, tools): (&str, &[ToolView]),
    steering: &[SteeringMessage],
    last: bool,
    row: impl Fn(Part) -> Row,
) -> Vec<Row> {
    let mut parts = Vec::new();
    let (mut from_byte, mut from_tool) = (0, 0);
    let mut rest = text;
    for n in 0..=steering.len() {
        // The record can come from another host, so its places are not trusted to be in order.
        let (to_byte, to_tool) = steering
            .get(n)
            .map_or((text.len(), tools.len()), |message| {
                (
                    text.floor_char_boundary(message.reply_bytes).max(from_byte),
                    message.tool_calls.clamp(from_tool, tools.len()),
                )
            });
        let (mut piece, below) = rest.split_at(to_byte - from_byte);
        rest = below;
        if from_byte > 0 {
            piece = piece.trim_start();
        }
        if !rest.is_empty() {
            piece = piece.trim_end();
        }
        let tools = &tools[from_tool..to_tool];
        let kept = (last && n == steering.len()) || !piece.is_empty() || !tools.is_empty();
        parts.push(kept.then(|| Part {
            key: format!("reply-{turn_id}-{n}").into(),
            text: piece.to_owned().into(),
            tools: tools.to_vec(),
            carries_on: true,
        }));
        (from_byte, from_tool) = (to_byte, to_tool);
    }
    if let Some(end) = parts.iter_mut().rev().flatten().next() {
        end.carries_on = false;
    }

    let mut rows = Vec::new();
    for (n, part) in parts.into_iter().enumerate() {
        rows.extend(part.map(&row));
        let message = steering.get(n);
        rows.extend(message.map(|m| my_row(&format!("{turn_id}-{n}"), &m.text, false, None)));
    }
    rows
}

/// A message of mine. `id` is its own, or its turn's, and `waiting` is set if it waits in line.
pub(super) fn my_row(id: &str, text: &str, scheduled: bool, waiting: Option<Waiting>) -> Row {
    Row::Mine {
        key: format!("mine-{id}").into(),
        text: text.to_owned().into(),
        scheduled,
        waiting,
    }
}
