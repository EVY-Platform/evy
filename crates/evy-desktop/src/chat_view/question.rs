//! What a permission question asks, ready to draw, and what I answered. `approval` draws it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use evy_host::api::{ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView, OwnerDecision};
use gpui::{ScrollHandle, Task};

use crate::format::escape_controls;

/// What I answered. `delivered` is false when the command channel was closed: the question then
/// says my answer did not reach EVY and offers no retry.
#[derive(Debug)]
pub(super) struct Answer {
    pub(super) decision: OwnerDecision,
    pub(super) delivered: bool,
}

#[derive(Debug, Default)]
pub(super) struct Approvals {
    /// Questions I answered. Their buttons stay disabled for as long as a snapshot lists them.
    pub(super) answers: HashMap<ApprovalKey, Answer>,
    pub(super) details_open: HashSet<ApprovalKey>,
    pub(super) shown: Option<ApprovalKey>,
    /// A question that just appeared ignores clicks for the arm delay, so a click aimed at the
    /// question it replaced cannot answer it.
    pub(super) armed: bool,
    pub(super) arm: Option<Task<()>>,
    /// The question's scrolling text, from the top for each new question.
    pub(super) body_scroll: ScrollHandle,
    /// Redraws the remaining time while any question waits.
    pub(super) tick: Option<Task<()>>,
    /// The question on screen.
    pub(super) asked: Option<Rc<ApprovalQuestion>>,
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
    pub(super) expires_at_ms: i64,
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
pub(super) fn offered(view: &ApprovalView) -> Vec<(OwnerDecision, String)> {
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

/// A button's element id. It carries the request key, so a new question gets new elements and a
/// keyboard focus left on the last question's button cannot answer it.
pub fn choice_id(request: &ApprovalKey, decision: OwnerDecision) -> String {
    format!("approval-{}-{}", decision_id(decision), request.0)
}

pub(super) fn prepare(view: &ApprovalView) -> ApprovalQuestion {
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
