//! The transcript: the rows of the open chat, how they are rebuilt, and how each is drawn.

use std::ops::Range;

use evy_contracts::record::short_id;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{ToolStatus, ToolView};
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    Styled as _, WeakEntity, div, prelude::FluentBuilder as _, relative,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{h_flex, text::TextView, v_flex};

use super::message::{by_time, message_card};
use super::reply::unsaved_rows;
use super::state::Row;
use super::waiting::waiting_mark;
use super::{ChatView, EngineLink};
use crate::composer::content_max_width;
use crate::settings::{ThemeSettings, current};

impl ChatView {
    pub(super) fn host_label(&self, origin: &str) -> Option<SharedString> {
        if origin == self.snapshot.host_id {
            return None;
        }
        let name = self
            .snapshot
            .peers
            .iter()
            .find(|p| p.id == origin)
            .and_then(|p| p.name.clone())
            .unwrap_or_else(|| short_id(origin).to_string());
        Some(name.into())
    }

    /// The rows from the reply in progress on: its own, what EVY said since it began, and what waits
    /// for a turn. `said` of the messages are above them.
    fn tail_rows(&self, said: usize) -> Vec<Row> {
        let later = &self.messages[said..];
        let reply = self.visible_active();
        let reply =
            reply.map(|reply| (reply.started_at_ms, unsaved_rows(reply, !self.is_paused())));
        let (mut rows, before) = by_time(reply.into_iter().collect(), later);
        rows.extend(later[before..].iter().cloned().map(Row::Message));
        rows.extend(self.starting_row());
        rows.extend(self.waiting_rows());
        rows
    }

    /// Builds the rows from the turns and messages by time, with what waits for a turn below.
    pub(super) fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let (mut rows, said) = by_time(self.blocks(), &self.messages);
        self.settled = (rows.len(), said);
        rows.extend(self.tail_rows(said));
        self.replace_rows_from(0, rows, cx);
    }

    /// Builds the rows that the reply in progress and the waiting line can change. The turns that
    /// ended are not built again, so a chunk costs the same however long the chat is.
    pub(super) fn rebuild_tail_rows(&mut self, cx: &mut Context<Self>) {
        let (rows, said) = self.settled;
        let tail = self.tail_rows(said);
        self.replace_rows_from(rows, tail, cx);
    }

    /// Replace the rows from `start` on with `tail` and splice only what changed into the
    /// scroller, so streaming text remeasures one row and the list keeps following the end.
    fn replace_rows_from(&mut self, start: usize, tail: Vec<Row>, cx: &mut Context<Self>) {
        let old_len = self.rows.len();
        let (changed, count) = changed_rows(&self.rows[start..], &tail);
        self.rows.truncate(start);
        self.rows.extend(tail);
        if changed.is_empty() && count == 0 {
            return;
        }
        let changed = start + changed.start..start + changed.end;
        self.scroller.update(cx, |s, cx| {
            assert_eq!(
                s.item_count(),
                old_len,
                "the scroller holds one item for each row"
            );
            let spliced = s.splice(changed, count, cx);
            assert!(spliced, "the scroller took the changed rows");
        });
        cx.notify();
    }

    pub(super) fn render_row(view: &WeakEntity<Self>, ix: usize, cx: &mut App) -> AnyElement {
        let Some((row, last, answers)) = view.upgrade().and_then(|v| {
            let view = v.read(cx);
            let row = view.rows.get(ix)?.clone();
            let answers = view.engine == EngineLink::Open;
            Some((row, ix + 1 == view.rows.len(), answers))
        }) else {
            return div().into_any_element();
        };
        let settings = current(cx);
        let t = &settings.theme;
        let body = match row {
            Row::Mine {
                key,
                text,
                scheduled,
                waiting,
            } => v_flex()
                .w_full()
                .items_end()
                .pt(t.spacing.xxxl)
                .child(
                    v_flex()
                        .id(SharedString::from(format!("transcript-{ix}")))
                        .test_support()
                        .block_mouse_except_scroll()
                        .max_w(relative(settings.chat.bubble_max_width_fraction))
                        .px(t.spacing.xl)
                        .py(t.spacing.lg)
                        .rounded(t.radii.large)
                        .bg(t.palette.bubble)
                        .border(t.border_width)
                        .border_color(t.palette.border_strong)
                        .text_size(t.text.message)
                        .line_height(t.line_heights.message)
                        .text_color(t.palette.foreground)
                        .when(scheduled, |el| {
                            el.child(
                                div()
                                    .text_size(t.text.small)
                                    .text_color(t.palette.muted_foreground)
                                    .child("Scheduled prompt"),
                            )
                        })
                        .child(SelectableText::new(key, text)),
                )
                .children(waiting.map(|waiting| waiting_mark(t, waiting, view.clone())))
                .into_any_element(),
            Row::Reply {
                key,
                text,
                runtime,
                from,
                tools,
                carries_on,
            } => reply_column(t, ix, &tools)
                .child(reply_text(t, key, text))
                .when(!carries_on, |el| {
                    el.child(reply_tag(t, runtime, from, false))
                })
                .into_any_element(),
            Row::Streaming {
                key,
                text,
                runtime,
                thinking,
                replying,
                tools,
                carries_on,
            } => reply_column(t, ix, &tools)
                .when(text.is_empty() && !carries_on, |el| {
                    el.child(
                        div()
                            .text_size(t.text.message)
                            .text_color(t.palette.muted_foreground)
                            .child(if thinking { "Thinking…" } else { "…" }),
                    )
                })
                .when(!text.is_empty(), |el| el.child(reply_text(t, key, text)))
                .when(!carries_on, |el| {
                    el.child(reply_tag(t, runtime, None, replying))
                })
                .into_any_element(),
            Row::Message(message) => message_card(t, message, answers, view).into_any_element(),
            Row::Notice { text, error } => div()
                .id(SharedString::from(format!("transcript-{ix}")))
                .test_support()
                .block_mouse_except_scroll()
                .w_full()
                .pt(t.spacing.lg)
                .text_size(t.text.small)
                .text_color(if error {
                    t.palette.red
                } else {
                    t.palette.muted_foreground
                })
                .child(text)
                .into_any_element(),
        };
        h_flex()
            .w_full()
            .justify_center()
            .px(t.spacing.xxxl)
            .when(last, |el| el.pb(t.spacing.xxxl))
            .child(
                div()
                    .w_full()
                    .max_w(content_max_width(settings))
                    .child(body),
            )
            .into_any_element()
    }
}

/// The rows of `old` that are not in `new`, and how many of `new` take their place: what is left
/// between the rows both start with and those both end with.
fn changed_rows(old: &[Row], new: &[Row]) -> (Range<usize>, usize) {
    let same = |(a, b): &(&Row, &Row)| a == b;
    let above = old.iter().zip(new).take_while(same).count();
    let (old_rest, new_rest) = (&old[above..], &new[above..]);
    let below = (old_rest.iter().rev())
        .zip(new_rest.iter().rev())
        .take_while(same)
        .count();
    (above..old.len() - below, new_rest.len() - below)
}

fn reply_text(t: &ThemeSettings, key: SharedString, text: SharedString) -> impl IntoElement {
    div()
        .w_full()
        .text_size(t.text.message)
        .line_height(t.line_heights.message)
        .text_color(t.palette.foreground)
        .child(TextView::markdown(key, text).selectable(true))
}

fn reply_tag(
    t: &ThemeSettings,
    runtime: RuntimeKind,
    from: Option<SharedString>,
    streaming: bool,
) -> impl IntoElement {
    let pill = |text: SharedString| {
        div()
            .px(t.spacing.md)
            .py(t.spacing.xxs)
            .rounded(t.radii.small)
            .bg(t.palette.elevated)
            .border(t.border_width)
            .border_color(t.palette.border)
            .text_color(t.palette.muted_foreground)
            .child(text)
    };
    h_flex()
        .gap(t.spacing.sm)
        .text_size(t.text.small)
        .child(pill(runtime.display_name().into()))
        .when_some(from, |el, from| {
            el.child(pill(format!("from {from}").into()))
        })
        .when(streaming, |el| {
            el.child(
                div()
                    .text_color(t.palette.subtle_foreground)
                    .child("replying…"),
            )
        })
}

fn reply_column(
    t: &'static ThemeSettings,
    ix: usize,
    tools: &[ToolView],
) -> impl IntoElement + ParentElement {
    v_flex()
        .id(SharedString::from(format!("transcript-{ix}")))
        .test_support()
        .block_mouse_except_scroll()
        .w_full()
        .pt(t.spacing.xl)
        .gap(t.spacing.lg)
        .children(tools.iter().map(|activity| tool_status(t, activity)))
}

fn tool_status(t: &ThemeSettings, activity: &ToolView) -> impl IntoElement {
    let name = activity.title.as_deref().unwrap_or("Tool");
    let status = match activity.status {
        ToolStatus::Queued => "queued",
        ToolStatus::Running => "running",
        ToolStatus::Completed => "completed",
        ToolStatus::Failed => "failed",
    };
    div()
        .text_size(t.text.small)
        .text_color(t.palette.muted_foreground)
        .child(format!("{name} · {status}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_view::reply::my_row;

    fn rows(texts: &[&str]) -> Vec<Row> {
        (texts.iter())
            .map(|text| my_row(text, text, false, None))
            .collect()
    }

    #[test]
    fn only_the_rows_that_differ_are_replaced() {
        for (old, new, changed) in [
            // A chunk of the reply above two waiting messages.
            (
                &["me", "One", "m1", "m2"][..],
                &["me", "One two", "m1", "m2"][..],
                (1..2, 1),
            ),
            // The first of them moves into the reply.
            (
                &["me", "One", "m1"],
                &["me", "One", "m1", "", "m2"],
                (3..3, 2),
            ),
            (&["me", "m1", "m2"], &["me", "m2"], (1..2, 0)),
            // Rows that repeat are not counted from both ends.
            (&["a", "a"], &["a", "a", "a"], (2..2, 1)),
            (&["a", "a", "a"], &["a"], (1..3, 0)),
            (&["a"], &["a"], (1..1, 0)),
            (&[], &["a"], (0..0, 1)),
        ] {
            assert_eq!(
                changed_rows(&rows(old), &rows(new)),
                changed,
                "{old:?} {new:?}"
            );
        }
    }
}
