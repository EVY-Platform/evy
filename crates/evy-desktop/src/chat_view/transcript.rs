//! The transcript: the rows of the open chat, how they are rebuilt, and how each is drawn.

use evy_contracts::record::short_id;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{ConversationTurn, ToolStatus, ToolView};
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    Styled as _, WeakEntity, div, prelude::FluentBuilder as _, relative,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{h_flex, text::TextView, v_flex};

use super::state::Row;
use super::waiting::waiting_mark;
use super::{ChatView, content_max_width};
use crate::settings::{ThemeSettings, current};

impl ChatView {
    fn host_label(&self, origin: &str) -> Option<SharedString> {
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

    /// Every row, and how many of them show saved and pending turns.
    fn compute_rows(&self) -> (Vec<Row>, usize) {
        let mut rows = Vec::new();
        for t in &self.turns {
            rows.extend(turn_rows(t, self.host_label(&t.origin)));
        }
        for p in &self.pending {
            rows.extend(turn_rows(p, None));
        }
        let saved = rows.len();
        rows.extend(self.tail_rows());
        (rows, saved)
    }

    /// The rows after the saved and pending turns: the active reply's, then the waiting messages.
    fn tail_rows(&self) -> Vec<Row> {
        let mut rows = self.active_rows();
        rows.extend(self.waiting_rows());
        rows
    }

    fn active_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(active) = self.visible_active() {
            rows.push(Row::Mine {
                key: "mine-active".into(),
                text: active.user_text.clone().into(),
                scheduled: active.scheduled,
                waiting: None,
            });
            if !active.text.is_empty() || !active.tools.is_empty() || active.failure.is_none() {
                rows.push(Row::Streaming {
                    text: active.text.clone().into(),
                    runtime: active.runtime,
                    thinking: active.thinking,
                    replying: active.failure.is_none(),
                    tools: active.tools.clone(),
                });
            }
            if let Some((error, cancelled)) = &active.failure {
                rows.push(Row::Notice {
                    text: if *cancelled {
                        "I stopped this reply.".into()
                    } else {
                        format!("EVY couldn't finish this reply: {error}").into()
                    },
                    error: !cancelled,
                });
            }
        }
        rows
    }

    pub(super) fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let (rows, saved) = self.compute_rows();
        self.saved_rows = saved;
        self.replace_rows_from(0, rows, cx);
    }

    pub(super) fn rebuild_tail_rows(&mut self, cx: &mut Context<Self>) {
        let tail = self.tail_rows();
        self.replace_rows_from(self.saved_rows, tail, cx);
    }

    /// Replace the rows from `start` on with `tail` and splice only what changed into the
    /// scroller, so streaming text remeasures one row and the list keeps following the tail.
    fn replace_rows_from(&mut self, start: usize, tail: Vec<Row>, cx: &mut Context<Self>) {
        let common = start
            + self.rows[start..]
                .iter()
                .zip(&tail)
                .take_while(|(a, b)| a == b)
                .count();
        let old_len = self.rows.len();
        self.rows.truncate(start);
        self.rows.extend(tail);
        let new_len = self.rows.len();
        if common == old_len && common == new_len {
            return;
        }
        self.scroller.update(cx, |s, cx| {
            assert_eq!(
                s.item_count(),
                old_len,
                "the scroller holds one item for each row"
            );
            let spliced = s.splice(common..old_len, new_len - common, cx);
            assert!(spliced, "the scroller took the changed rows");
        });
        cx.notify();
    }

    pub(super) fn render_row(view: &WeakEntity<Self>, ix: usize, cx: &mut App) -> AnyElement {
        let Some((row, last, commands)) = view.upgrade().and_then(|v| {
            let view = v.read(cx);
            let row = view.rows.get(ix)?.clone();
            Some((row, ix + 1 == view.rows.len(), view.commands.clone()))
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
                .children(waiting.map(|id| waiting_mark(t, &id, commands)))
                .into_any_element(),
            Row::Reply {
                key,
                text,
                runtime,
                from,
                tools,
            } => reply_column(t, ix, &tools)
                .child(reply_text(t, key, text))
                .child(reply_tag(t, runtime, from, false))
                .into_any_element(),
            Row::Streaming {
                text,
                runtime,
                thinking,
                replying,
                tools,
            } => reply_column(t, ix, &tools)
                .when(text.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(t.text.message)
                            .text_color(t.palette.muted_foreground)
                            .child(if thinking { "Thinking…" } else { "…" }),
                    )
                })
                .when(!text.is_empty(), |el| {
                    el.child(reply_text(t, "reply-streaming".into(), text))
                })
                .child(reply_tag(t, runtime, None, replying))
                .into_any_element(),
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

/// A saved (or pending) turn's two rows: my message and the reply, `from` another host if set.
fn turn_rows(t: &ConversationTurn, from: Option<SharedString>) -> [Row; 2] {
    [
        Row::Mine {
            key: format!("mine-{}", t.id).into(),
            text: t.user_text.clone().into(),
            scheduled: t.scheduled,
            waiting: None,
        },
        Row::Reply {
            key: format!("reply-{}", t.id).into(),
            text: t.assistant_text.clone().into(),
            runtime: t.runtime,
            from,
            tools: t.tool_activity.clone(),
        },
    ]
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
