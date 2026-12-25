//! The permission question of the chat.
//!
//! The chat shows the oldest unanswered question above the composer when its chat is open; the
//! composer's background-chat link opens it otherwise. Every string from the engine is shown
//! through [`escape_controls`]. The buttons sit below the question's scrolling text, so a long
//! preview cannot push them out of reach.
//!
//! Only a question's own buttons answer it: Enter in the composer never does, and Stop stays in the
//! composer. Withdrawal and timeout (the key leaves the snapshot), the engine stopping and the
//! window closing all clear the question.

use std::collections::HashSet;
use std::rc::Rc;

use evy_host::api::{ApprovalKey, ApprovalView, Command, OwnerDecision};
use evy_host::fresh::now_ms;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    div, prelude::FluentBuilder as _, relative,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};

use super::question::{Answer, ApprovalPrompt, choice_id, offered, prepare};
use super::{ChatView, EngineLink};
use crate::composer::content_max_width;
use crate::format::countdown;
use crate::settings::{DesktopSettings, ThemeSettings};

impl ChatView {
    /// The question on screen: the oldest pending one, when its chat is open.
    pub fn approval_prompt(&self) -> Option<ApprovalPrompt> {
        let asked = Rc::clone(self.approvals.asked.as_ref()?);
        let key = &asked.request;
        let answer = self.approvals.answers.get(key);
        let ms_left = asked.expires_at_ms.saturating_sub(now_ms());
        Some(ApprovalPrompt {
            remaining: format!("{} left", countdown(ms_left)),
            expired: ms_left <= 0,
            more: self.snapshot.pending_approvals.len().saturating_sub(1),
            details_open: self.approvals.details_open.contains(key),
            answered: answer.map(|given| given.decision),
            undelivered: answer.is_some_and(|given| !given.delivered),
            asked,
        })
    }

    pub fn asking_elsewhere(&self) -> Option<&str> {
        self.oldest_question()
            .filter(|q| self.open.as_deref() != Some(q.conversation_id.as_str()))
            .map(|q| q.conversation_id.as_str())
    }

    fn oldest_question(&self) -> Option<&ApprovalView> {
        if self.engine != EngineLink::Open {
            return None;
        }
        self.snapshot.pending_approvals.first()
    }

    pub(super) fn shown_question(&self) -> Option<&ApprovalView> {
        self.oldest_question()
            .filter(|q| self.open.as_deref() == Some(q.conversation_id.as_str()))
    }

    /// Forget what no longer applies, re-arm a newly shown question and keep the countdown
    /// running while any question waits.
    pub(super) fn sync_question(&mut self, cx: &mut Context<Self>) {
        let live = self.engine == EngineLink::Open;
        let pending: HashSet<&ApprovalKey> = if live {
            self.snapshot
                .pending_approvals
                .iter()
                .map(|q| &q.request)
                .collect()
        } else {
            HashSet::new()
        };
        let a = &mut self.approvals;
        a.answers.retain(|key, _| pending.contains(key));
        a.details_open.retain(|key| pending.contains(key));

        let shown = self.shown_question().map(|q| q.request.clone());
        if shown != self.approvals.shown {
            self.approvals.shown.clone_from(&shown);
            self.approvals.armed = false;
            self.approvals.body_scroll = ScrollHandle::new();
            let delay = self.settings.chat.approval.arm_delay;
            self.approvals.arm = shown.map(|key| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    crate::gone::update(&this, cx, |this, cx| {
                        if this.approvals.shown.as_ref() == Some(&key) {
                            this.approvals.armed = true;
                            cx.notify();
                        }
                    });
                })
            });
        }

        if self.oldest_question().is_none() {
            self.approvals.tick = None;
        } else if self.approvals.tick.is_none() {
            let tick = self.settings.chat.approval.countdown_tick;
            self.approvals.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(tick).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        self.approvals.asked = self.shown_question().map(prepare).map(Rc::new);
    }

    /// Sends my answer once, and only while `request`, the key the button was drawn for, is still
    /// the question on screen.
    fn answer(&mut self, request: &ApprovalKey, decision: OwnerDecision, cx: &mut Context<Self>) {
        let Some(view) = self.shown_question() else {
            return;
        };
        if view.request != *request
            || !self.approvals.armed
            || self.approvals.answers.contains_key(request)
            || view.expires_at_ms <= now_ms()
            || !offered(view).iter().any(|(d, _)| *d == decision)
        {
            return;
        }
        let delivered = self
            .commands
            .send(Command::ResolvePermission {
                request: request.clone(),
                decision,
            })
            .is_ok();
        self.approvals.answers.insert(
            request.clone(),
            Answer {
                decision,
                delivered,
            },
        );
        cx.notify();
    }

    fn toggle_details(&mut self, request: &ApprovalKey, cx: &mut Context<Self>) {
        if !self.approvals.details_open.remove(request) {
            self.approvals.details_open.insert(request.clone());
        }
        cx.notify();
    }

    pub(super) fn render_approval(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.approval_prompt()?;
        let settings = self.settings;
        let t = &settings.theme;
        let a = &settings.chat.approval;
        let card = v_flex()
            .id("approval")
            .test_support()
            .block_mouse_except_scroll()
            .w_full()
            .max_w(content_max_width(settings))
            .min_h_0()
            .p(t.spacing.lg)
            .gap(t.spacing.lg)
            .rounded(t.radii.large)
            .bg(t.palette.panel)
            .border(t.border_width)
            .border_color(t.palette.accent)
            .text_size(t.text.normal)
            .child(self.render_question_body(&prompt, cx))
            .child(
                v_flex()
                    .flex_none()
                    .gap(t.spacing.md)
                    .child(self.render_choices(&prompt, cx))
                    .children(answer_status(t, &prompt).map(|(text, color)| {
                        div()
                            .id("approval-status")
                            .test_support()
                            .text_size(t.text.small)
                            .text_color(color)
                            .child(text)
                    })),
            );

        Some(
            v_flex()
                .id("approval-pad")
                .flex_none()
                .w_full()
                .max_h(relative(a.max_height_fraction))
                .items_center()
                .px(t.spacing.xxxl)
                .pt(t.spacing.md)
                .child(card)
                .into_any_element(),
        )
    }

    /// The buttons, disabled once I answered or the time ran out.
    fn render_choices(
        &self,
        prompt: &ApprovalPrompt,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let asked = &prompt.asked;
        let key = &asked.request;
        let inert = prompt.answered.is_some() || prompt.expired;
        let buttons = asked.choices.iter().map(|(decision, label)| {
            let decision = *decision;
            let request = key.clone();
            Button::new(SharedString::from(choice_id(key, decision)))
                .small()
                .label(label.clone())
                .when(decision == OwnerDecision::Approve, ButtonVariants::primary)
                .disabled(inert)
                .on_click(cx.listener(move |this, _, _, cx| this.answer(&request, decision, cx)))
        });
        h_flex()
            .id("approval-choices")
            .test_support()
            .flex_wrap()
            .gap(self.settings.theme.spacing.md)
            .children(buttons)
    }

    /// What EVY asks, in the scrolling part of the card.
    fn render_question_body(
        &self,
        prompt: &ApprovalPrompt,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let asked = &prompt.asked;
        let settings = self.settings;
        let t = &settings.theme;
        let key = &asked.request;
        v_flex()
            .id("approval-body")
            .test_support()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.approvals.body_scroll)
            .gap(t.spacing.md)
            .child(
                div()
                    .text_size(t.text.small)
                    .text_color(t.palette.muted_foreground)
                    .child(question_caption(prompt)),
            )
            .child(
                div()
                    .text_size(t.text.message)
                    .line_height(t.line_heights.message)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.palette.foreground)
                    .child(SelectableText::new(
                        SharedString::from(format!("approval-question-{}", key.0)),
                        asked.question.clone(),
                    )),
            )
            .when(!asked.explanation.is_empty(), |el| {
                el.child(div().text_color(t.palette.secondary_foreground).child(
                    SelectableText::new(
                        SharedString::from(format!("approval-explanation-{}", key.0)),
                        asked.explanation.clone(),
                    ),
                ))
            })
            .when(!asked.facts.is_empty(), |el| {
                el.child(
                    v_flex()
                        .id("approval-effect")
                        .test_support()
                        .gap(t.spacing.xs)
                        .p(t.spacing.md)
                        .rounded(t.radii.small)
                        .bg(t.palette.elevated)
                        .children(asked.facts.iter().enumerate().map(|(i, (label, value))| {
                            fact_row(
                                settings,
                                SharedString::from(format!("approval-fact-{i}-{}", key.0)),
                                label,
                                value,
                            )
                        })),
                )
            })
            .child(
                div()
                    .text_size(t.text.small)
                    .text_color(if asked.clipped {
                        t.palette.yellow
                    } else {
                        t.palette.muted_foreground
                    })
                    .child(asked.covers.clone()),
            )
            .children(self.render_details(prompt, cx))
            .vertical_scrollbar(&self.approvals.body_scroll)
    }

    /// The runtime name, command or diff, behind its toggle.
    fn render_details(
        &self,
        prompt: &ApprovalPrompt,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let details = prompt.asked.details.as_ref()?;
        let t = &self.settings.theme;
        let key = &prompt.asked.request;
        let details_open = prompt.details_open;
        let toggle_key = key.clone();
        Some(
            v_flex()
                .gap(t.spacing.md)
                .child(
                    h_flex().child(
                        Button::new("approval-details-toggle")
                            .ghost()
                            .small()
                            .label(if details_open {
                                "Hide details"
                            } else {
                                "Show details"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_details(&toggle_key, cx);
                            })),
                    ),
                )
                .when(details_open, |el| {
                    el.child(
                        div()
                            .id("approval-details")
                            .test_support()
                            .p(t.spacing.md)
                            .rounded(t.radii.small)
                            .bg(t.palette.background)
                            .border(t.border_width)
                            .border_color(t.palette.border)
                            .font_family(t.mono_font.clone())
                            .text_size(t.text.small)
                            .line_height(t.line_heights.small)
                            .text_color(t.palette.secondary_foreground)
                            .child(SelectableText::new(
                                SharedString::from(format!("approval-details-text-{}", key.0)),
                                details.clone(),
                            )),
                    )
                }),
        )
    }
}

/// The line above the question: its subject, where it came from, the time left and the queue.
fn question_caption(prompt: &ApprovalPrompt) -> String {
    let asked = &prompt.asked;
    let mut parts = vec![asked.subject.clone()];
    if asked.scheduled {
        parts.push("Started by a schedule".into());
    }
    parts.push(prompt.remaining.clone());
    if prompt.more > 0 {
        parts.push(match prompt.more {
            1 => "1 more question waiting".to_string(),
            n => format!("{n} more questions waiting"),
        });
    }
    parts.join(" · ")
}

fn fact_row(
    settings: &DesktopSettings,
    text_id: SharedString,
    label: &str,
    value: &str,
) -> impl IntoElement + use<> {
    let t = &settings.theme;
    h_flex()
        .items_start()
        .gap(t.spacing.lg)
        .child(
            div()
                .flex_none()
                .w(settings.chat.approval.fact_label_width)
                .text_color(t.palette.muted_foreground)
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(t.palette.foreground)
                .child(SelectableText::new(text_id, value.to_owned())),
        )
}

/// What became of my answer, or that the time for one ran out.
fn answer_status(t: &ThemeSettings, prompt: &ApprovalPrompt) -> Option<(SharedString, Hsla)> {
    if prompt.undelivered {
        Some((
            "EVY didn't get my answer because it isn't running, so nothing was allowed.".into(),
            t.palette.red,
        ))
    } else if let Some(decision) = prompt.answered {
        let label = prompt
            .asked
            .choices
            .iter()
            .find(|(d, _)| *d == decision)
            .map_or_default(|(_, label)| label.clone());
        Some((
            format!("Sent “{label}”. Waiting for EVY…").into(),
            t.palette.muted_foreground,
        ))
    } else if prompt.expired {
        Some((
            "Time ran out, so nothing was allowed.".into(),
            t.palette.yellow,
        ))
    } else {
        None
    }
}
