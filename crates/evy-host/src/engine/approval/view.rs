//! Owner-facing wording, previews and choices. Decisions stay with the engine.
use super::super::grants::approval_kind;
use super::super::{
    Core,
    facts::Shown,
    policy::{Check, Kind, Risk},
    turn::Turn,
};
use super::{CheckedOp, allow_once};
use crate::acp::{PermissionRequest, ToolKind};
use crate::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView,
    OwnerDecision,
};
use crate::contracts::{PERMISSIONS, fill};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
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
    /// What each category is about, as the owner would say it.
    pub subjects: BTreeMap<String, String>,
    pub revoke_failed: String,
    pub refresh_failed: String,
    pub turn_errors: TurnErrors,
    pub own_stops: OwnStops,
    pub runtime_stops: RuntimeStops,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Questions {
    /// Reading a web page whose subject is protected.
    pub page: QuestionText,
    pub page_action: QuestionText,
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
    pub page: String,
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

/// Why EVY stopped a runtime itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct OwnStops {
    /// The runtime ran a call no check allowed.
    pub unchecked: OwnStop,
    /// Its hook did not attach the session.
    pub not_attached: OwnStop,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct OwnStop {
    /// How the turn ended, with `{runtime}`.
    pub turn: String,
    /// Why the runtime stays stopped, with `{runtime}` and `{stop}`.
    pub runtime: String,
}

/// How a stop of a runtime went.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::engine) struct RuntimeStops {
    /// The stop while it runs.
    pub stopping: String,
    pub exited: String,
    pub killed: String,
    /// The connection's end was not seen.
    pub unknown: String,
    /// With `{stop}` and `{ids}`: what the runtime's commands left running.
    pub left_running: String,
    /// With `{stop}` and `{error}`.
    pub cleanup_failed: String,
}

const TEXT_JSON: &str = include_str!("../../../../../config/contracts/approval-text.json");

pub(super) static TEXT: LazyLock<ApprovalText> = LazyLock::new(|| {
    crate::contracts::load(
        ("config/contracts/approval-text.json", TEXT_JSON),
        ApprovalText::validate,
    )
});

impl ApprovalText {
    fn validate(&self) -> Result<()> {
        let vocabulary = &PERMISSIONS.vocabulary;
        let mut wanted: BTreeSet<&String> = vocabulary.categories.iter().collect();
        wanted.insert(&vocabulary.unknown_category);
        ensure!(
            self.subjects.keys().collect::<BTreeSet<_>>() == wanted,
            "subjects must name every category and the unknown one"
        );
        ensure!(
            self.subjects.values().all(|words| !words.trim().is_empty()),
            "every subject needs words"
        );
        Ok(())
    }
}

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

#[expect(clippy::string_slice, reason = "cut at a char boundary")]
fn clip(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    (text[..text.floor_char_boundary(max)].to_owned(), true)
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

    pub(super) fn check_view(
        &self,
        turn: &Turn,
        entry: &CheckedOp,
        check: &Check,
        key: ApprovalKey,
    ) -> ApprovalView {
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
        let (template, values, effect): (&QuestionText, Vec<(&str, String)>, Vec<ApprovalFact>) =
            match (&entry.shown, check.kind) {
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
                (Shown::File { path }, Kind::Action) if entry.op.target_version().is_some() => {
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
            };
        let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let arguments = serde_json::to_string_pretty(entry.op.parameters()).unwrap_or_default();
        let header = fill(
            &text.details,
            &[
                ("runtime", entry.op.runtime().display_name()),
                ("tool", entry.tool.as_str()),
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
            runtime: entry.op.runtime(),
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
            expires_at_ms: entry.expires_at_ms,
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
            expires_at_ms: self.clock.ms_at(deadline),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A category without words of its own is an error when the text loads, never a vague
    /// question.
    #[test]
    fn every_category_needs_its_own_words() {
        let with = |change: &dyn Fn(&mut BTreeMap<String, String>)| {
            let mut text: ApprovalText = serde_json::from_str(TEXT_JSON).unwrap();
            change(&mut text.subjects);
            text.validate()
        };
        with(&|_| {}).unwrap();
        let vocabulary = &PERMISSIONS.vocabulary;
        for category in vocabulary
            .categories
            .iter()
            .chain([&vocabulary.unknown_category])
        {
            let missing = with(&|subjects| drop(subjects.remove(category)));
            assert!(missing.is_err(), "{category} is missing");
            let empty = with(&|subjects| drop(subjects.insert(category.clone(), " ".to_owned())));
            assert!(empty.is_err(), "{category} is empty");
        }
        let extra = with(&|subjects| drop(subjects.insert("nothing".to_owned(), "x".to_owned())));
        assert!(extra.is_err());
    }
}
