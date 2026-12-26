//! Owner-facing questions: wording, previews and choices of one check or one runtime question.
//! Decisions stay with the engine.

use std::collections::VecDeque;
use std::path::Path;

use crate::acp::{PermissionRequest, ToolKind};
use crate::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView,
    OwnerDecision,
};
use crate::engine::facts::accounts::Step;
use crate::engine::facts::{self, Shown, asked_address};
use crate::engine::grants::approval_kind;
use crate::engine::policy::table::{EffectKind, Kind, Risk};
use crate::engine::policy::{Check, Operation};
use crate::engine::texts::{QuestionText, TEXT};
use crate::text::head;
use evy_contracts::fill;
use evy_contracts::runtime_names::RuntimeKind;

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

fn approval_risk(risk: Risk) -> ApprovalRisk {
    match risk {
        Risk::Low => ApprovalRisk::Low,
        Risk::Medium => ApprovalRisk::Medium,
        Risk::High => ApprovalRisk::High,
    }
}

fn clip(text: &str, max: usize) -> (String, bool) {
    (head(text, max).to_owned(), text.len() > max)
}

/// Where and when a question is asked.
pub(super) struct Asked {
    pub request: ApprovalKey,
    pub conversation_id: String,
    pub scheduled: bool,
    pub expires_at_ms: i64,
    /// Bytes of details it may show.
    pub details_budget: usize,
}

/// How the question about `check` of `op` is worded: its text, the values that fill it, and the
/// facts shown beside it.
fn wording(
    op: &Operation,
    tool: &str,
    shown: &Shown,
    check: &Check,
) -> (
    &'static QuestionText,
    Vec<(&'static str, String)>,
    Vec<ApprovalFact>,
) {
    let text = &*TEXT;
    let labels = &text.labels;
    // An unknown subject is worded by the one the classifier predicted, where it named one.
    let worded = check.wording.as_ref().unwrap_or(&check.category);
    // Every category has one: checked when the text loads.
    let subject = text.subjects[worded.as_str()].clone();
    let fact = |label: &str, value: String| ApprovalFact {
        label: label.to_owned(),
        value,
    };
    if facts::unknown_page(op) {
        let Shown::Page { site, url } = shown else {
            return (&text.questions.unknown_address, Vec::new(), Vec::new());
        };
        let address = url::Url::parse(url).map_or_else(|_| site.clone(), |u| asked_address(&u));
        return (
            &text.questions.unknown_page,
            vec![("address", address)],
            vec![
                fact(&labels.site, site.clone()),
                fact(&labels.page, url.clone()),
            ],
        );
    }
    match (shown, check.kind) {
        (Shown::Tool, _) => {
            let runtime = op.runtime().display_name().to_owned();
            let named = vec![("runtime", runtime), ("tool", tool.to_owned())];
            (&text.questions.unknown_tool, named, Vec::new())
        }
        (Shown::Account(step), kind) => account_wording(step, kind, op.effect().kind()),
        // A page names its subject and its site; the step itself is in the details.
        (Shown::Page { site, url }, kind) => (
            match kind {
                Kind::Access => &text.questions.page,
                Kind::Action => &text.questions.page_action,
            },
            vec![("subject", subject), ("site", site.clone())],
            vec![
                fact(&labels.site, site.clone()),
                fact(&labels.page, url.clone()),
            ],
        ),
        (Shown::File { path }, Kind::Action) if op.target_version().is_some() => {
            let file = file_name(path).to_owned();
            (
                &text.questions.overwrite,
                vec![("file", file)],
                vec![fact(&labels.file, path.clone())],
            )
        }
        // A command asks only what its resource needs, in the same words as any other
        // tool, with the exact command and folder beside the question.
        (Shown::Command { command, folder }, kind) => (
            match kind {
                Kind::Access => &text.questions.access,
                Kind::Action => &text.questions.action,
            },
            vec![("subject", subject)],
            vec![
                fact(&labels.command, command.clone()),
                fact(&labels.folder, folder.clone()),
            ],
        ),
        (shown, kind) => {
            let effect = match shown {
                Shown::File { path } => vec![fact(&labels.file, path.clone())],
                _ => Vec::new(),
            };
            let template = match kind {
                Kind::Access => &text.questions.access,
                Kind::Action => &text.questions.action,
            };
            (template, vec![("subject", subject)], effect)
        }
    }
}

/// How a question about a step in an account is worded. It shows what the step does there, line by line.
fn account_wording(
    step: &Step,
    kind: Kind,
    effect: EffectKind,
) -> (
    &'static QuestionText,
    Vec<(&'static str, String)>,
    Vec<ApprovalFact>,
) {
    let text = &*TEXT;
    let words = &text.account_steps[&step.action];
    let account = [("account", step.holder.as_str())];
    let lines = step.lines.iter().map(|(line, value)| ApprovalFact {
        label: text.account_labels[line].clone(),
        // A field given as empty is cleared.
        value: if value.is_empty() {
            text.empty_value.clone()
        } else {
            value.clone()
        },
    });
    let question = match kind {
        Kind::Access if effect == EffectKind::Read => &text.questions.account_access,
        Kind::Access => &text.questions.account_edit,
        Kind::Action => &text.questions.account_action,
    };
    let values = vec![
        ("data", words.data.clone()),
        ("account", step.holder.clone()),
        ("step", fill(&words.step, &account)),
        ("saved", fill(&words.saved, &account)),
    ];
    (question, values, lines.collect())
}

/// The next question of the checks still `pending`, and how many of them its answer meets. A question
/// about a step in an account shows all the step does there, so one answer meets every check of it. A
/// step that only reads is asked as access, and any other as the action it is.
pub(super) fn next_question<'a>(
    shown: &Shown,
    effect: EffectKind,
    pending: &'a VecDeque<Check>,
) -> Option<(&'a Check, usize)> {
    match shown {
        Shown::Account(_) if effect == EffectKind::Read => Some((pending.front()?, pending.len())),
        Shown::Account(_) => Some((pending.back()?, pending.len())),
        _ => Some((pending.front()?, 1)),
    }
}

/// The question about `op`, which `tool` asked to run and whose verified target is `shown`.
pub(super) fn check_view(
    asked: Asked,
    op: &Operation,
    tool: &str,
    shown: &Shown,
    check: &Check,
) -> ApprovalView {
    let text = &*TEXT;
    let (template, values, effect) = wording(op, tool, shown, check);
    let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let arguments = format!("{:#}", op.parameters());
    let header = fill(
        &text.details,
        &[("runtime", op.runtime().display_name()), ("tool", tool)],
    );
    let (details, clipped) = clip(&format!("{header}\n{arguments}"), asked.details_budget);
    let remembers = (template.remembers.as_ref()).filter(|_| check.remember && !clipped);
    let remember = remembers.is_some();
    let mut explanation = fill(&template.explanation, &values);
    if remember {
        explanation = format!("{explanation} {}", text.remember_explanation);
    }
    if clipped {
        explanation = format!("{explanation} {}", text.clipped_explanation);
    }
    let mut choices = Vec::new();
    if !clipped {
        choices.push(ApprovalChoice {
            decision: OwnerDecision::Approve,
            label: template.approve.clone(),
        });
    }
    if remember {
        choices.push(ApprovalChoice {
            decision: OwnerDecision::Remember,
            label: text.choices.remember.clone(),
        });
    }
    choices.push(ApprovalChoice {
        decision: OwnerDecision::Decline,
        label: text.choices.decline.clone(),
    });
    ApprovalView {
        request: asked.request,
        conversation_id: asked.conversation_id,
        runtime: op.runtime(),
        scheduled: asked.scheduled,
        kind: approval_kind(check.kind),
        risk: approval_risk(check.risk),
        category: check.category.as_str().to_owned(),
        remembers: remembers.map(|saved| fill(saved, &values)),
        question: fill(&template.question, &values),
        explanation,
        effect,
        details,
        details_clipped: clipped,
        choices,
        expires_at_ms: asked.expires_at_ms,
    }
}

/// The runtime's own question. `approvable` says it offers a way to allow the step just once.
pub(super) fn native_view(
    asked: Asked,
    runtime: RuntimeKind,
    request: &PermissionRequest,
    approvable: bool,
) -> ApprovalView {
    let text = &*TEXT;
    let native = match request.kind {
        Some(ToolKind::Edit | ToolKind::Move) => &text.native.edit,
        Some(ToolKind::Delete) => &text.native.delete,
        Some(ToolKind::Execute) => &text.native.execute,
        Some(ToolKind::Read | ToolKind::Search) => &text.native.read,
        _ => &text.native.other,
    };
    let kind = match request.kind {
        Some(ToolKind::Read | ToolKind::Search) => ApprovalKind::Access,
        _ => ApprovalKind::Action,
    };
    let header = fill(
        &text.details,
        &[
            ("runtime", runtime.display_name()),
            ("tool", request.title.as_deref().unwrap_or_default()),
        ],
    );
    let (details, clipped) = clip(
        &format!("{header}\n{}", request.preview),
        asked.details_budget,
    );
    let clipped = clipped || request.preview_clipped;
    let mut explanation = text.native.explanation.clone();
    let mut choices = Vec::new();
    if clipped {
        explanation = format!("{explanation} {}", text.clipped_explanation);
    } else if approvable {
        choices.push(ApprovalChoice {
            decision: OwnerDecision::Approve,
            label: native.approve.clone(),
        });
    }
    choices.push(ApprovalChoice {
        decision: OwnerDecision::Decline,
        label: text.choices.decline.clone(),
    });
    let effect = (request.title.clone())
        .map(|title| ApprovalFact {
            label: text.labels.step.clone(),
            value: title,
        })
        .into_iter()
        .collect();
    ApprovalView {
        request: asked.request,
        conversation_id: asked.conversation_id,
        runtime,
        scheduled: asked.scheduled,
        kind,
        risk: ApprovalRisk::Medium,
        category: native.category.clone(),
        remembers: None,
        question: native.question.clone(),
        explanation,
        effect,
        details,
        details_clipped: clipped,
        choices,
        expires_at_ms: asked.expires_at_ms,
    }
}
