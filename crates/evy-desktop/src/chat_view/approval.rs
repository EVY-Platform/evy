//! Permission questions and the permissions panel of the chat.
//!
//! **The question.** `HostSnapshot::pending_approvals` lists every unanswered question, oldest
//! first, in every snapshot. The chat shows the oldest one above the composer when its chat is
//! open: the question, why EVY asks, the exact effect as label and value rows, what my answer
//! covers (what remembering would keep; a high-risk action binds to this one operation and offers
//! no remember choice), the time left, how many more questions wait, a marker when a schedule
//! started the work, and one button per choice with the verb the engine chose, always with a way
//! to decline. Runtime names, commands and diffs sit behind "Show details", as inert selectable
//! text that scrolls with the question. Every string from the engine is shown through
//! [`escape_controls`]. When the engine says the details were shortened, approving is not
//! offered: only declining. The question never grows past its share of the chat column, and the
//! buttons sit below its scrolling text, so a long preview cannot push them out of reach.
//!
//! When the oldest question belongs to a chat that is not open, the composer's background-chat
//! link (the hidden reply's "Show reply") opens it and says EVY is asking.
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
//!
//! **Permissions panel.** The header's "Permissions" button opens a panel over the chat: the
//! permissions EVY remembers on this host, each with Revoke (`Command::RevokeGrant`). The grant
//! stays listed until a snapshot no longer has it. [`evy_host::api::Event::GrantRevoked`] clears
//! the in-flight mark: a failed write is shown and can be retried, and a failed refresh says the
//! withdrawal already committed. "What did EVY do?" asks on the history channel
//! ([`evy_host::api::HistoryRequest::Permissions`]). A failed read is shown and can be retried; it is not an
//! empty history. A reply for a closed panel, or for an earlier request, is ignored. Neither the
//! grants nor the history is ever added to the transcript.

use std::collections::{HashMap, HashSet};

use evy_host::api::{
    ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView, AuditOutcome, AuditView, Command,
    GrantView, OwnerDecision, RevokeOutcome,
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

use super::{ChatView, content_max_width};
use crate::format::{countdown, escape_controls, relative_time, short_date};
use crate::settings::ThemeSettings;

/// An answer I gave, and whether it reached EVY.
#[derive(Debug)]
struct Answer {
    decision: OwnerDecision,
    delivered: bool,
}

/// What the chat keeps between snapshots about the questions and the permissions panel.
#[derive(Debug, Default)]
pub(super) struct Approvals {
    /// Questions I answered. Their buttons stay disabled until a snapshot no longer lists them.
    answers: HashMap<ApprovalKey, Answer>,
    /// Questions whose details I opened.
    details_open: HashSet<ApprovalKey>,
    /// The question on screen, and whether its buttons take clicks yet.
    shown: Option<ApprovalKey>,
    armed: bool,
    arm: Option<Task<()>>,
    /// The question's scrolling text, from the top for each new question.
    body_scroll: ScrollHandle,
    /// Redraws the remaining time while any question waits.
    tick: Option<Task<()>>,
    panel_open: bool,
    panel_scroll: ScrollHandle,
    /// Grants whose withdrawal has not been answered yet. A second click sends nothing.
    /// Cleared when `Event::GrantRevoked` arrives, and dropped if a snapshot no longer lists them.
    revoking: HashSet<String>,
    /// A failed withdrawal can be retried on the same row.
    revoke_error: HashMap<String, String>,
    /// A successful withdrawal can remove the row before its refresh warning arrives.
    refresh_error: Option<String>,
    /// A panel command did not reach EVY.
    panel_failure: bool,
    /// The last permission history a current read returned, newest first. Absent until a read
    /// succeeds. A failed read is [`Self::history_error`], not an empty list.
    history: Option<Vec<AuditView>>,
    /// The read in flight failed. Not "nothing has happened".
    history_error: Option<String>,
    /// Bumped for each read and when the panel closes, so an older reply is dropped.
    history_generation: u64,
    /// Drop the receiver when the panel closes or a newer read replaces it.
    history_read: Option<Task<()>>,
    /// Escaped question text. Rebuilt when the question changes, not on each countdown tick.
    prepared: Option<Prepared>,
}

/// The question on screen with engine strings already escaped. Owned here so a countdown tick
/// does not escape or copy the detail preview again while it is collapsed.
#[derive(Debug)]
struct Prepared {
    request: ApprovalKey,
    question: String,
    explanation: String,
    facts: Vec<(String, String)>,
    subject: String,
    covers: String,
    choices: Vec<(OwnerDecision, String)>,
    /// Present when the engine sent details. Copied into the tree only while they are open.
    details: Option<String>,
    clipped: bool,
    scheduled: bool,
    expires_at_ms: i64,
}

/// The question on screen, as drawn: every engine string already escaped.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the question, not one state"
)]
pub struct ApprovalPrompt {
    pub request: ApprovalKey,
    pub question: String,
    pub explanation: String,
    /// The exact effect: label and value.
    pub facts: Vec<(String, String)>,
    /// The subject and kind of question, e.g. "email action".
    pub subject: String,
    /// What my answer covers, or why approving is not offered.
    pub covers: String,
    /// "1 min 45 s left".
    pub remaining: String,
    /// The deadline has passed on this Mac's clock: nothing can be answered.
    pub expired: bool,
    /// Further questions waiting after this one.
    pub more: usize,
    /// A schedule started the work that asks.
    pub scheduled: bool,
    /// The buttons, in display order. Decline is always one of them.
    pub choices: Vec<(OwnerDecision, String)>,
    /// Runtime name, command or diff; `None` when there are none.
    pub details: Option<String>,
    pub details_open: bool,
    /// The full action cannot be shown: only declining is offered.
    pub clipped: bool,
    /// What I answered, while EVY has not taken the question away yet.
    pub answered: Option<OwnerDecision>,
    /// My answer did not reach EVY.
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

/// What my answer covers, in plain words.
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

/// The subject and the kind of question: "email action", "calendar access".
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

/// The id of a question's button: `approval-<approve|remember|decline>-<request key>`.
pub fn choice_id(request: &ApprovalKey, decision: OwnerDecision) -> String {
    format!("approval-{}-{}", decision_id(decision), request.0)
}

/// How the permissions panel names an outcome.
fn outcome_label(outcome: AuditOutcome) -> &'static str {
    match outcome {
        AuditOutcome::Requested => "Asked",
        AuditOutcome::Allowed => "Allowed",
        AuditOutcome::Denied => "Declined",
        AuditOutcome::Expired => "Timed out",
        AuditOutcome::Cancelled => "Cancelled",
        AuditOutcome::Revoked => "Withdrawn",
        AuditOutcome::Dispatched => "Started",
        AuditOutcome::Completed => "Done",
        AuditOutcome::Failed => "Failed",
        AuditOutcome::Unknown => "Not sure it happened",
    }
}

fn outcome_color(t: &ThemeSettings, outcome: AuditOutcome) -> Hsla {
    match outcome {
        AuditOutcome::Allowed | AuditOutcome::Completed => t.palette.green,
        AuditOutcome::Failed => t.palette.red,
        AuditOutcome::Unknown | AuditOutcome::Dispatched => t.palette.yellow,
        AuditOutcome::Requested
        | AuditOutcome::Denied
        | AuditOutcome::Expired
        | AuditOutcome::Cancelled
        | AuditOutcome::Revoked => t.palette.muted_foreground,
    }
}

/// A remembered permission in plain words.
fn grant_text(grant: &GrantView) -> String {
    let category = escape_controls(&grant.category);
    let mut parts = vec![match grant.kind {
        ApprovalKind::Access => format!("EVY can see {category}"),
        ApprovalKind::Action => format!("EVY can take {category} actions"),
    }];
    parts.extend(grant.account.as_deref().map(escape_controls));
    parts.extend(grant.scope.as_deref().map(escape_controls));
    parts.join(" · ")
}

fn prepare(view: &ApprovalView) -> Prepared {
    Prepared {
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
    // ---- read access (tests) --------------------------------------------------------------------

    /// The question on screen: the oldest pending one, when its chat is open.
    pub fn approval_prompt(&self) -> Option<ApprovalPrompt> {
        let prepared = self.approvals.prepared.as_ref()?;
        let key = &prepared.request;
        let answer = self.approvals.answers.get(key);
        let more = self.snapshot.pending_approvals.len().saturating_sub(1);
        let ms_left = prepared.expires_at_ms.saturating_sub(now_ms());
        Some(ApprovalPrompt {
            request: key.clone(),
            question: prepared.question.clone(),
            explanation: prepared.explanation.clone(),
            facts: prepared.facts.clone(),
            subject: prepared.subject.clone(),
            covers: prepared.covers.clone(),
            remaining: format!("{} left", countdown(ms_left)),
            expired: ms_left <= 0,
            more,
            scheduled: prepared.scheduled,
            choices: prepared.choices.clone(),
            details: prepared.details.clone(),
            details_open: self.approvals.details_open.contains(key),
            clipped: prepared.clipped,
            answered: answer.map(|given| given.decision),
            undelivered: answer.is_some_and(|given| !given.delivered),
        })
    }

    /// The chat of the oldest pending question when that chat is not open.
    pub fn asking_elsewhere(&self) -> Option<&str> {
        self.oldest_question()
            .filter(|q| self.open.as_deref() != Some(q.conversation_id.as_str()))
            .map(|q| q.conversation_id.as_str())
    }

    pub fn permissions_open(&self) -> bool {
        self.approvals.panel_open
    }

    /// The last permission history EVY sent, newest first.
    pub fn permission_history(&self) -> Option<&[AuditView]> {
        self.approvals.history.as_deref()
    }

    // ---- state ----------------------------------------------------------------------------------

    /// The oldest pending question while EVY can still take an answer.
    fn oldest_question(&self) -> Option<&ApprovalView> {
        if self.closing || self.engine_gone {
            return None;
        }
        self.snapshot.pending_approvals.first()
    }

    /// The oldest pending question when its chat is open.
    pub(super) fn shown_question(&self) -> Option<&ApprovalView> {
        self.oldest_question()
            .filter(|q| self.open.as_deref() == Some(q.conversation_id.as_str()))
    }

    /// After a snapshot, opening a chat, the engine stopping or the window closing: forget what
    /// no longer applies, re-arm a newly shown question and keep the countdown running while
    /// any question waits.
    pub(super) fn sync_approvals(&mut self, cx: &mut Context<Self>) {
        let live = !(self.closing || self.engine_gone);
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
        let grants: HashSet<&str> = self.snapshot.grants.iter().map(|g| g.id.as_str()).collect();
        a.revoking.retain(|id| grants.contains(id.as_str()));
        a.revoke_error.retain(|id, _| grants.contains(id.as_str()));
        if !live {
            a.panel_open = false;
            a.history = None;
            a.history_error = None;
            a.history_generation = a.history_generation.wrapping_add(1);
        }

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
        self.approvals.prepared = self.shown_question().map(prepare);
        cx.notify();
    }

    /// My answer to the question drawn for `request`. Sends nothing unless that question is still
    /// the one on screen, its buttons are armed, I have not answered it yet, it has not expired
    /// and it offers `decision`.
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

    pub(super) fn toggle_permissions(&mut self, cx: &mut Context<Self>) {
        self.approvals.panel_open = !self.approvals.panel_open;
        self.approvals.panel_failure = false;
        if !self.approvals.panel_open {
            // A reply still in flight belongs to the panel that asked, not the next one.
            self.approvals.history_generation = self.approvals.history_generation.wrapping_add(1);
            self.approvals.history_error = None;
            self.approvals.history_read = None;
        }
        cx.notify();
    }

    fn revoke(&mut self, grant: &str, cx: &mut Context<Self>) {
        if self.approvals.revoking.contains(grant)
            || !self.snapshot.grants.iter().any(|g| g.id == grant)
        {
            return;
        }
        let sent = self.commands.send(Command::RevokeGrant {
            grant: grant.to_string(),
        });
        match sent {
            Ok(()) => {
                self.approvals.revoke_error.remove(grant);
                self.approvals.revoking.insert(grant.to_string());
            }
            Err(_) => self.approvals.panel_failure = true,
        }
        cx.notify();
    }

    /// `Event::GrantRevoked`: the withdrawal is no longer in flight. The grant stays listed
    /// until a snapshot drops it. A failed write can be retried; a failed refresh means it
    /// committed.
    pub(super) fn grant_revoked(
        &mut self,
        grant: &str,
        outcome: &RevokeOutcome,
        cx: &mut Context<Self>,
    ) {
        self.approvals.revoking.remove(grant);
        match outcome {
            RevokeOutcome::RefreshFailed { message } => {
                self.approvals.refresh_error = Some(message.clone());
            }
            RevokeOutcome::Failed { message } => {
                self.approvals
                    .revoke_error
                    .insert(grant.to_string(), message.clone());
            }
            RevokeOutcome::Revoked | RevokeOutcome::Absent => {
                self.approvals.refresh_error = None;
                self.approvals.revoke_error.remove(grant);
            }
        }
        cx.notify();
    }

    fn request_history(&mut self, cx: &mut Context<Self>) {
        if self.closing || self.engine_gone {
            self.approvals.panel_failure = true;
            cx.notify();
            return;
        }
        self.approvals.history_generation = self.approvals.history_generation.wrapping_add(1);
        let generation = self.approvals.history_generation;
        self.approvals.history_error = None;
        let history = self.history.clone();
        self.approvals.history_read = Some(cx.spawn(async move |this, cx| {
            let reply = crate::history::permissions(&history).await;
            let _ = this.update(cx, |this, cx| {
                this.apply_permission_history(generation, reply, cx);
            });
        }));
        cx.notify();
    }

    fn apply_permission_history(
        &mut self,
        generation: u64,
        reply: Result<Vec<AuditView>, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.approvals.history_generation || !self.approvals.panel_open {
            return;
        }
        match reply {
            Ok(rows) => {
                self.approvals.history = Some(rows);
                self.approvals.history_error = None;
            }
            Err(message) => self.approvals.history_error = Some(message),
        }
        cx.notify();
    }

    // ---- rendering ------------------------------------------------------------------------------

    /// The question above the composer, when its chat is open.
    pub(super) fn render_approval(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prepared = self.approvals.prepared.as_ref()?;
        let settings = self.settings;
        let t = &settings.theme;
        let a = &settings.chat.approval;
        let key = prepared.request.clone();
        let answered = self
            .approvals
            .answers
            .get(&key)
            .map(|given| (given.decision, given.delivered));
        let ms_left = prepared.expires_at_ms.saturating_sub(now_ms());
        let expired = ms_left <= 0;
        let inert = answered.is_some() || expired;
        let details_open = self.approvals.details_open.contains(&key);
        let more = self.snapshot.pending_approvals.len().saturating_sub(1);

        let mut marks: Vec<String> = vec![prepared.subject.clone()];
        if prepared.scheduled {
            marks.push("Started by a schedule".into());
        }
        marks.push(format!("{} left", countdown(ms_left)));
        if more > 0 {
            marks.push(match more {
                1 => "1 more question waiting".to_string(),
                n => format!("{n} more questions waiting"),
            });
        }

        let facts = prepared
            .facts
            .iter()
            .enumerate()
            .map(|(i, (label, value))| {
                h_flex()
                    .items_start()
                    .gap(t.spacing.lg)
                    .child(
                        div()
                            .flex_none()
                            .w(a.fact_label_width)
                            .text_color(t.palette.muted_foreground)
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.palette.foreground)
                            .child(SelectableText::new(
                                SharedString::from(format!("approval-fact-{i}-{}", key.0)),
                                value.clone(),
                            )),
                    )
            });

        let details = prepared.details.as_ref().map(|details| {
            let toggle_key = key.clone();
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
                })
        });

        let status: Option<(SharedString, Hsla)> = if answered
            .is_some_and(|(_, delivered)| !delivered)
        {
            Some((
                "EVY didn't get my answer because it isn't running, so nothing was allowed.".into(),
                t.palette.red,
            ))
        } else if let Some((decision, _)) = answered {
            let label = prepared
                .choices
                .iter()
                .find(|(d, _)| *d == decision)
                .map_or_default(|(_, label)| label.clone());
            Some((
                format!("Sent “{label}”. Waiting for EVY…").into(),
                t.palette.muted_foreground,
            ))
        } else if expired {
            Some((
                "Time ran out, so nothing was allowed.".into(),
                t.palette.yellow,
            ))
        } else {
            None
        };

        let buttons = prepared.choices.iter().map(|(decision, label)| {
            let decision = *decision;
            let request = key.clone();
            Button::new(SharedString::from(choice_id(&key, decision)))
                .small()
                .label(label.clone())
                .when(decision == OwnerDecision::Approve, ButtonVariants::primary)
                .disabled(inert)
                .on_click(cx.listener(move |this, _, _, cx| this.answer(&request, decision, cx)))
        });

        let body = v_flex()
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
                    .child(marks.join(" · ")),
            )
            .child(
                div()
                    .text_size(t.text.message)
                    .line_height(t.line_heights.message)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.palette.foreground)
                    .child(SelectableText::new(
                        SharedString::from(format!("approval-question-{}", key.0)),
                        prepared.question.clone(),
                    )),
            )
            .when(!prepared.explanation.is_empty(), |el| {
                el.child(div().text_color(t.palette.secondary_foreground).child(
                    SelectableText::new(
                        SharedString::from(format!("approval-explanation-{}", key.0)),
                        prepared.explanation.clone(),
                    ),
                ))
            })
            .when(!prepared.facts.is_empty(), |el| {
                el.child(
                    v_flex()
                        .id("approval-effect")
                        .test_support()
                        .gap(t.spacing.xs)
                        .p(t.spacing.md)
                        .rounded(t.radii.small)
                        .bg(t.palette.elevated)
                        .children(facts),
                )
            })
            .child(
                div()
                    .text_size(t.text.small)
                    .text_color(if prepared.clipped {
                        t.palette.yellow
                    } else {
                        t.palette.muted_foreground
                    })
                    .child(prepared.covers.clone()),
            )
            .children(details)
            .vertical_scrollbar(&self.approvals.body_scroll);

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
            .child(body)
            .child(
                v_flex()
                    .flex_none()
                    .gap(t.spacing.md)
                    .child(
                        h_flex()
                            .id("approval-choices")
                            .test_support()
                            .flex_wrap()
                            .gap(t.spacing.md)
                            .children(buttons),
                    )
                    .children(status.map(|(text, color)| {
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

    /// The permissions panel over the chat, when open.
    pub(super) fn render_permissions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.approvals.panel_open {
            return None;
        }
        let settings = self.settings;
        let t = &settings.theme;
        let now = now_ms();
        let grants = &self.snapshot.grants;

        let grant_rows = grants.iter().enumerate().map(|(i, grant)| {
            let text = grant_text(grant);
            let revoking = self.approvals.revoking.contains(&grant.id);
            let error = self.approvals.revoke_error.get(&grant.id).cloned();
            let id = grant.id.clone();
            let error_id = id.clone();
            h_flex()
                .id(SharedString::from(format!("grant-{i}")))
                .test_support()
                .aria_label(text.clone())
                .gap(t.spacing.lg)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_color(t.palette.foreground).child(text))
                        .child(
                            div()
                                .text_size(t.text.small)
                                .text_color(t.palette.muted_foreground)
                                .child(format!("Expires {}", short_date(grant.expires_at_ms))),
                        )
                        .when_some(error, |el, message| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("revoke-error-{error_id}")))
                                    .test_support()
                                    .aria_label(message.clone())
                                    .text_size(t.text.small)
                                    .text_color(t.palette.red)
                                    .child(message),
                            )
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("revoke-{}", grant.id)))
                        .small()
                        .label(if revoking { "Revoking…" } else { "Revoke" })
                        .disabled(revoking)
                        .on_click(cx.listener(move |this, _, _, cx| this.revoke(&id, cx))),
                )
        });

        let history = if let Some(message) = self.approvals.history_error.clone() {
            Some(
                div()
                    .id("permission-history-error")
                    .test_support()
                    .aria_label(message.clone())
                    .text_size(t.text.small)
                    .text_color(t.palette.red)
                    .child(message)
                    .into_any_element(),
            )
        } else {
            self.approvals.history.as_ref().map(|history| {
                v_flex()
                    .gap(t.spacing.sm)
                    .when(history.is_empty(), |el| {
                        el.child(
                            div()
                                .id("permission-history-empty")
                                .test_support()
                                .aria_label("EVY hasn't asked for anything yet.")
                                .text_color(t.palette.muted_foreground)
                                .child("EVY hasn't asked for anything yet."),
                        )
                    })
                    .children(history.iter().enumerate().map(|(i, line)| {
                        let label = outcome_label(line.outcome);
                        let summary = escape_controls(&line.summary);
                        h_flex()
                            .id(SharedString::from(format!("history-{i}")))
                            .test_support()
                            .aria_label(format!("{label}: {summary}"))
                            .items_start()
                            .gap(t.spacing.md)
                            .child(
                                div()
                                    .flex_none()
                                    .px(t.spacing.sm)
                                    .rounded(t.radii.small)
                                    .bg(t.palette.elevated)
                                    .text_size(t.text.small)
                                    .text_color(outcome_color(t, line.outcome))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(t.palette.secondary_foreground)
                                    .child(summary),
                            )
                            // The decision table alone would not have asked: EVY's own check did.
                            .when(line.added_by_evy, |el| {
                                let added = "EVY added this check";
                                el.child(
                                    div()
                                        .id(SharedString::from(format!("history-{i}-added")))
                                        .test_support()
                                        .aria_label(added)
                                        .flex_none()
                                        .px(t.spacing.sm)
                                        .rounded(t.radii.small)
                                        .bg(t.palette.elevated)
                                        .text_size(t.text.small)
                                        .text_color(t.palette.muted_foreground)
                                        .child(added),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(t.text.small)
                                    .text_color(t.palette.subtle_foreground)
                                    .child(relative_time(line.ts_ms, now)),
                            )
                    }))
                    .into_any_element()
            })
        };

        let heading = |text: &'static str| {
            div()
                .text_size(t.text.small)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.palette.muted_foreground)
                .child(text)
        };

        Some(
            v_flex()
                .id("permissions")
                .test_support()
                .block_mouse_except_scroll()
                .flex_none()
                .max_h(relative(settings.chat.approval.panel_max_height_fraction))
                .overflow_y_scroll()
                .track_scroll(&self.approvals.panel_scroll)
                .mx(t.spacing.xxxl)
                .my(t.spacing.md)
                .p(t.spacing.lg)
                .gap(t.spacing.lg)
                .rounded(t.radii.medium)
                .bg(t.palette.panel)
                .border(t.border_width)
                .border_color(t.palette.border_strong)
                .text_size(t.text.normal)
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.palette.foreground)
                                .child("Permissions"),
                        )
                        .child(
                            Button::new("close-permissions")
                                .ghost()
                                .small()
                                .label("Close")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_permissions(cx)),
                                ),
                        ),
                )
                .child(heading("What EVY may do without asking"))
                .when(grants.is_empty(), |el| {
                    el.child(
                        div()
                            .text_color(t.palette.muted_foreground)
                            .child("EVY isn't remembering any permissions."),
                    )
                })
                .when_some(self.approvals.refresh_error.clone(), |el, message| {
                    el.child(
                        div()
                            .id("grants-refresh-error")
                            .test_support()
                            .aria_label(message.clone())
                            .text_size(t.text.small)
                            .text_color(t.palette.red)
                            .child(message),
                    )
                })
                .children(grant_rows)
                .child(
                    h_flex()
                        .justify_between()
                        .child(heading("What EVY did"))
                        .child(
                            Button::new("show-history")
                                .small()
                                .label("What did EVY do?")
                                .on_click(cx.listener(|this, _, _, cx| this.request_history(cx))),
                        ),
                )
                .children(history)
                .when(self.approvals.panel_failure, |el| {
                    el.child(
                        div()
                            .text_size(t.text.small)
                            .text_color(t.palette.red)
                            .child("EVY isn't running, so nothing changed."),
                    )
                })
                .vertical_scrollbar(&self.approvals.panel_scroll)
                .into_any_element(),
        )
    }
}
