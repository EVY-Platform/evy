//! Owner-facing wording, previews and choices. Decisions stay with the engine.
use super::super::grants::approval_kind;
use super::super::{
    Core,
    facts::Shown,
    policy::{Category, Check, Kind, Risk},
    turn::Turn,
};
use super::{GateOp, allow_once};
use crate::acp::{PermissionRequest, ToolKind};
use crate::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView,
    OwnerDecision,
};
use crate::contracts::{fill, wire_name};
use crate::record::now_ms;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use tokio::time::Instant;

/// `config/contracts/approval-text.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalText {
    pub questions: Questions,
    pub native: NativeTexts,
    pub choices: ChoiceLabels,
    pub remember_explanation: String,
    pub clipped_explanation: String,
    pub labels: FactLabels,
    /// The first line of a question's details: which runtime asked with which tool.
    pub details: String,
    pub recurrence: BTreeMap<String, String>,
    pub list_separator: String,
    /// What each category is about, as the owner would say it.
    pub subjects: BTreeMap<String, String>,
    pub revoke_failed: String,
    pub refresh_failed: String,
    pub turn_errors: TurnErrors,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Questions {
    pub page: QuestionText,
    pub submit: QuestionText,
    pub send: QuestionText,
    pub pay: QuestionText,
    pub overwrite: QuestionText,
    pub access: QuestionText,
    pub action: QuestionText,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QuestionText {
    pub question: String,
    pub explanation: String,
    pub approve: String,
    pub remembers: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeTexts {
    pub edit: NativeText,
    pub delete: NativeText,
    pub execute: NativeText,
    pub read: NativeText,
    pub other: NativeText,
    pub explanation: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeText {
    pub question: String,
    pub approve: String,
    pub category: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChoiceLabels {
    pub remember: String,
    pub decline: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FactLabels {
    pub site: String,
    pub receiver: String,
    pub page: String,
    pub recipients: String,
    pub amount: String,
    pub billing: String,
    pub command: String,
    pub folder: String,
    pub file: String,
    pub step: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TurnErrors {
    pub expired: String,
    pub too_many_questions: String,
}

pub(super) static TEXT: LazyLock<ApprovalText> = LazyLock::new(|| {
    crate::config::defaults::embedded(
        "config/contracts/approval-text.json",
        include_str!("../../../../../config/contracts/approval-text.json"),
    )
});

/// The file's own name, as the overwrite question shows it.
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

/// `text` cut to at most `max` bytes on a character boundary.
fn clip(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

impl Core {
    /// Bytes of details every other waiting question already shows.
    fn details_budget(&self, turn: &Turn) -> usize {
        let limits = &self.config.settings.engine().approvals.limits;
        let used: usize = turn
            .approvals
            .questions
            .iter()
            .map(|q| q.view.details.len())
            .sum();
        limits.preview_bytes.saturating_sub(used).min(
            self.config
                .settings
                .engine()
                .acp
                .limits
                .permission_preview_bytes,
        )
    }

    pub(super) fn gate_view(
        &self,
        turn: &Turn,
        gate: &GateOp,
        check: &Check,
        key: ApprovalKey,
    ) -> ApprovalView {
        let text = &*TEXT;
        let labels = &text.labels;
        let subject = (text.subjects.get(check.category.as_str()))
            .or_else(|| text.subjects.get(Category::unknown().as_str()))
            .cloned()
            .unwrap_or_default();
        let fact = |label: &str, value: String| ApprovalFact {
            label: label.to_owned(),
            value,
        };
        let sites = |site: &str, receiver: &str| {
            let mut facts = vec![fact(&labels.site, site.to_owned())];
            if receiver != site {
                facts.push(fact(&labels.receiver, receiver.to_owned()));
            }
            facts
        };
        let (template, values, effect): (&QuestionText, Vec<(&str, String)>, Vec<ApprovalFact>) =
            match (&gate.shown, check.kind) {
                (Shown::Page { site, url }, Kind::Access) => (
                    &text.questions.page,
                    vec![("site", site.clone())],
                    vec![
                        fact(&labels.site, site.clone()),
                        fact(&labels.page, url.clone()),
                    ],
                ),
                (
                    Shown::Payment {
                        site,
                        receiver,
                        terms,
                    },
                    _,
                ) => {
                    let amount = String::from(terms.amount.clone());
                    let recurrence = (text.recurrence.get(&wire_name(&terms.recurrence)))
                        .cloned()
                        .unwrap_or_else(|| wire_name(&terms.recurrence));
                    let mut effect = sites(site, receiver);
                    effect.push(fact(&labels.amount, format!("{amount} {}", terms.currency)));
                    effect.push(fact(&labels.billing, recurrence.clone()));
                    (
                        &text.questions.pay,
                        vec![
                            ("site", receiver.clone()),
                            ("amount", amount.clone()),
                            ("currency", terms.currency.clone()),
                            ("recurrence", recurrence),
                        ],
                        effect,
                    )
                }
                (
                    Shown::Form {
                        site,
                        receiver,
                        recipients,
                    },
                    Kind::Action,
                ) => {
                    let mut effect = sites(site, receiver);
                    let mut values = vec![("site", receiver.clone())];
                    let template = if recipients.is_empty() {
                        &text.questions.submit
                    } else {
                        let list = recipients.join(&text.list_separator);
                        effect.push(fact(&labels.recipients, list.clone()));
                        values.push(("recipients", list));
                        &text.questions.send
                    };
                    (template, values, effect)
                }
                (Shown::Form { site, .. }, Kind::Access) => (
                    &text.questions.page,
                    vec![("site", site.clone())],
                    vec![fact(&labels.site, site.clone())],
                ),
                (Shown::File { path }, Kind::Action) if gate.op.target_version().is_some() => {
                    let file = file_name(path).to_owned();
                    (
                        &text.questions.overwrite,
                        vec![("file", file.clone())],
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
                    vec![("subject", subject.clone())],
                    vec![
                        fact(&labels.command, command.clone()),
                        fact(&labels.folder, folder.clone()),
                    ],
                ),
                (shown, kind) => {
                    let effect = match shown {
                        Shown::File { path } => vec![fact(&labels.file, path.clone())],
                        Shown::Page { site, url } => vec![
                            fact(&labels.site, site.clone()),
                            fact(&labels.page, url.clone()),
                        ],
                        _ => Vec::new(),
                    };
                    let template = match kind {
                        Kind::Access => &text.questions.access,
                        Kind::Action => &text.questions.action,
                    };
                    (template, vec![("subject", subject.clone())], effect)
                }
            };
        let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let arguments = serde_json::to_string_pretty(gate.op.parameters()).unwrap_or_default();
        let header = fill(
            &text.details,
            &[
                ("runtime", gate.op.runtime().display_name()),
                ("tool", gate.tool.as_str()),
            ],
        );
        let (details, clipped) = clip(&format!("{header}\n{arguments}"), self.details_budget(turn));
        let remember = check.remember && !clipped;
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
            request: key,
            conversation_id: turn.conversation_id.clone(),
            runtime: gate.op.runtime(),
            scheduled: turn.scheduled.is_some(),
            kind: approval_kind(check.kind),
            risk: approval_risk(check.risk),
            category: check.category.as_str().to_owned(),
            remembers: remember.then(|| fill(&template.remembers, &values)),
            question: fill(&template.question, &values),
            explanation,
            effect,
            details,
            details_clipped: clipped,
            choices,
            expires_at_ms: gate.expires_at_ms,
        }
    }

    pub(super) fn native_view(
        &self,
        turn: &Turn,
        request: &PermissionRequest,
        key: ApprovalKey,
        deadline: Instant,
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
                ("runtime", turn.runtime.display_name()),
                ("tool", request.title.as_deref().unwrap_or_default()),
            ],
        );
        let (details, clipped) = clip(
            &format!("{header}\n{}", request.preview),
            self.details_budget(turn),
        );
        let clipped = clipped || request.preview_clipped;
        let mut explanation = text.native.explanation.clone();
        let mut choices = Vec::new();
        if clipped {
            explanation = format!("{explanation} {}", text.clipped_explanation);
        } else if allow_once(request).is_some() {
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
            request: key,
            conversation_id: turn.conversation_id.clone(),
            runtime: turn.runtime,
            scheduled: turn.scheduled.is_some(),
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
            expires_at_ms: now_ms()
                + deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as i64,
        }
    }
}
