//! The permission question of the chat.
//!
//! **The question.** The chat shows the oldest unanswered question above the composer when its chat
//! is open; the composer's background-chat link opens it otherwise. Every string from the engine is
//! shown through [`escape_controls`]. The buttons sit below the question's scrolling text, so a long
//! preview cannot push them out of reach.
//!
//! **Answering.** Each button is bound to the request key it was drawn for, and answers only
//! while that key is still the question on screen. A question that just appeared ignores clicks
//! for the arm delay, and its buttons are new elements (their ids carry the key), so neither a
//! click aimed at the question it replaced nor a keyboard focus left on that question's button
//! can answer it. After I answer, that question's buttons stay disabled until a snapshot no
//! longer lists its key: a repeat click sends nothing. If the command channel is closed, the
//! question says my answer did not reach EVY and offers no retry. Enter in the composer never
//! answers. Stop stays in the composer. Withdrawal and timeout (the key leaves the snapshot),
//! the engine stopping and the window closing all clear the question.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use evy_host::api::{
    ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView, Command, OwnerDecision,
};
use evy_host::record::now_ms;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, div, prelude::FluentBuilder as _, relative,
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

use super::{ChatView, EngineLink, content_max_width};
use crate::format::{countdown, escape_controls};
use crate::settings::{DesktopSettings, ThemeSettings};

#[derive(Debug)]
struct Answer {
    decision: OwnerDecision,
    delivered: bool,
}

#[derive(Debug, Default)]
pub(super) struct Approvals {
    /// Questions I answered. Their buttons stay disabled until a snapshot no longer lists them.
    answers: HashMap<ApprovalKey, Answer>,
    details_open: HashSet<ApprovalKey>,
    shown: Option<ApprovalKey>,
    armed: bool,
    arm: Option<Task<()>>,
    /// The question's scrolling text, from the top for each new question.
    body_scroll: ScrollHandle,
    /// Redraws the remaining time while any question waits.
    tick: Option<Task<()>>,
    /// The question on screen.
    asked: Option<Rc<ApprovalQuestion>>,
}

/// What a question asks, with every engine string already escaped. Prepared once and shared, so a
/// countdown tick does not escape or copy the detail preview again.
#[derive(Debug, PartialEq, Eq)]
pub struct ApprovalQuestion {
    pub request: ApprovalKey,
    pub question: String,
    pub explanation: String,
    /// The exact effect: label and value.
    pub facts: Vec<(String, String)>,
    /// The subject and kind of question, e.g. "email action".
    pub subject: String,
    /// What my answer covers, or why approving is not offered.
    pub covers: String,
    /// The buttons, in display order. Decline is always one of them.
    pub choices: Vec<(OwnerDecision, String)>,
    /// Runtime name, command or diff; `None` when there are none.
    pub details: Option<String>,
    /// The full action cannot be shown: only declining is offered.
    pub clipped: bool,
    pub scheduled: bool,
    expires_at_ms: i64,
}

/// The question on screen, as drawn now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub asked: Rc<ApprovalQuestion>,
    /// "1 min 45 s left".
    pub remaining: String,
    /// The deadline has passed on this Mac's clock: nothing can be answered.
    pub expired: bool,
    /// Further questions waiting after this one.
    pub more: usize,
    pub details_open: bool,
    /// What I answered, while EVY has not taken the question away yet.
    pub answered: Option<OwnerDecision>,
    pub undelivered: bool,
}

/// The buttons a question gets: the engine's choices in its order, without approval when the
/// action cannot be shown in full and without remembering when nothing may be kept (never at
/// high risk), plus a decline button if the engine offered none.
fn offered(view: &ApprovalView) -> Vec<(OwnerDecision, String)> {
    let mut choices: Vec<(OwnerDecision, String)> = Vec::new();
    for choice in &view.choices {
        let allowed = match choice.decision {
            OwnerDecision::Decline => true,
            OwnerDecision::Approve => !view.details_clipped,
            OwnerDecision::Remember => {
                !view.details_clipped && view.risk != ApprovalRisk::High && view.remembers.is_some()
            }
        };
        if allowed && !choices.iter().any(|(d, _)| *d == choice.decision) {
            choices.push((choice.decision, escape_controls(&choice.label)));
        }
    }
    if !choices.iter().any(|(d, _)| *d == OwnerDecision::Decline) {
        choices.push((OwnerDecision::Decline, "Don't allow".into()));
    }
    choices
}

fn covers(view: &ApprovalView) -> String {
    if view.details_clipped {
        return "EVY can't show this whole action, so I can only decline it.".into();
    }
    if view.risk == ApprovalRisk::High {
        return "My answer covers only this action. EVY will ask again next time.".into();
    }
    match &view.remembers {
        None => "My answer covers only this request.".into(),
        Some(remembers) => format!(
            "If I remember this, EVY won't ask again for {}. I can withdraw it in Permissions.",
            escape_controls(remembers)
        ),
    }
}

fn subject(view: &ApprovalView) -> String {
    let kind = match view.kind {
        ApprovalKind::Access => "access",
        ApprovalKind::Action => "action",
    };
    format!("{} {kind}", escape_controls(&view.category))
}

fn decision_id(decision: OwnerDecision) -> &'static str {
    match decision {
        OwnerDecision::Approve => "approve",
        OwnerDecision::Remember => "remember",
        OwnerDecision::Decline => "decline",
    }
}

pub fn choice_id(request: &ApprovalKey, decision: OwnerDecision) -> String {
    format!("approval-{}-{}", decision_id(decision), request.0)
}

fn prepare(view: &ApprovalView) -> ApprovalQuestion {
    ApprovalQuestion {
        request: view.request.clone(),
        question: escape_controls(&view.question),
        explanation: escape_controls(&view.explanation),
        facts: view
            .effect
            .iter()
            .map(|f| (escape_controls(&f.label), escape_controls(&f.value)))
            .collect(),
        subject: subject(view),
        covers: covers(view),
        choices: offered(view),
        details: (!view.details.is_empty()).then(|| escape_controls(&view.details)),
        clipped: view.details_clipped,
        scheduled: view.scheduled,
        expires_at_ms: view.expires_at_ms,
    }
}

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
                    let _ = this.update(cx, |this, cx| {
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
                    .child(question_marks(prompt).join(" · ")),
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
fn question_marks(prompt: &ApprovalPrompt) -> Vec<String> {
    let asked = &prompt.asked;
    let mut marks: Vec<String> = vec![asked.subject.clone()];
    if asked.scheduled {
        marks.push("Started by a schedule".into());
    }
    marks.push(prompt.remaining.clone());
    if prompt.more > 0 {
        marks.push(match prompt.more {
            1 => "1 more question waiting".to_string(),
            n => format!("{n} more questions waiting"),
        });
    }
    marks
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
