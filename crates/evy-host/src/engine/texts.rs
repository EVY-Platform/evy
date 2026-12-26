//! What the engine tells the owner in its own words, from `config/contracts/approval-text.json`:
//! the questions of a check, and how a turn or a runtime EVY stopped ended.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use evy_contracts::accounts::AccountAction;
use evy_contracts::load;
use serde::Deserialize;

use crate::engine::facts::accounts::Line;
use crate::engine::policy::table::PERMISSIONS;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalText {
    pub questions: Questions,
    pub native: NativeTexts,
    pub choices: ChoiceLabels,
    pub remember_explanation: String,
    pub clipped_explanation: String,
    pub labels: FactLabels,
    pub account_labels: BTreeMap<Line, String>,
    /// The words for each account tool that is checked.
    /// Shown for a value that is given and empty.
    pub empty_value: String,
    pub account_steps: BTreeMap<AccountAction, StepText>,
    pub accounts: AccountTexts,
    /// The first line of a question's details: which runtime asked with which tool.
    pub details: String,
    /// What each category is about, as the owner would say it.
    pub subjects: BTreeMap<String, String>,
    pub revoke_failed: String,
    pub refresh_failed: String,
    pub turn_errors: TurnErrors,
    pub unchecked: Unchecked,
    pub own_stops: OwnStops,
    pub runtime_stops: RuntimeStops,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Questions {
    /// Reading a web page whose subject is protected.
    pub page: QuestionText,
    pub page_action: QuestionText,
    /// A step on a page whose subject the model cannot tell, with its `{address}`.
    pub unknown_page: QuestionText,
    /// A step on a page EVY has no address of.
    pub unknown_address: QuestionText,
    /// A call of a tool EVY does not know, with its `{runtime}` and `{tool}`.
    pub unknown_tool: QuestionText,
    /// Reading an account, with its `{data}` and `{account}`.
    pub account_access: QuestionText,
    /// A change that needs only access, with its `{step}`, `{data}` and `{account}`.
    pub account_edit: QuestionText,
    /// Any other step in an account, with its `{step}` and `{saved}`.
    pub account_action: QuestionText,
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
    /// `None` for a question no answer to is ever saved.
    #[serde(default)]
    pub remembers: Option<String>,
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
pub(super) struct StepText {
    /// What of mine it touches.
    pub data: String,
    /// What it does with `{account}`, after "Can EVY".
    pub step: String,
    /// What a saved permission for it lets EVY do with `{account}`.
    pub saved: String,
}

/// What EVY says about connecting and using accounts: the first three to me, the others to the model.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountTexts {
    pub connected: String,
    pub not_connected: String,
    pub still_at_google: String,
    pub opened: String,
    pub scheduled: String,
    pub unchecked: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TurnErrors {
    pub expired: String,
    pub too_many_questions: String,
}

/// Why the classifier is not working.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Unchecked {
    /// Why the classifier failed during a task, with `{reason}`.
    pub failed_twice: String,
    /// Why no step can be checked, for `{reason}`, and what I can do about it.
    pub no_checker: String,
}

/// Why EVY stopped a runtime itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnStops {
    /// The runtime ran a call no check allowed.
    pub unchecked: OwnStop,
    /// Its hook did not attach the session.
    pub not_attached: OwnStop,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnStop {
    /// How the turn ended, with `{runtime}`.
    pub turn: String,
    /// Why the runtime stays stopped, with `{runtime}` and `{stop}`.
    pub runtime: String,
}

/// How a stop of a runtime went.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimeStops {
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

const TEXT_JSON: &str = include_str!("../../../../config/contracts/approval-text.json");

pub(super) static TEXT: LazyLock<ApprovalText> = LazyLock::new(|| {
    load(
        ("config/contracts/approval-text.json", TEXT_JSON),
        ApprovalText::validate,
    )
});

impl ApprovalText {
    fn validate(&self) -> Result<()> {
        ensure!(
            (self.subjects.keys()).eq(&PERMISSIONS.vocabulary.subjects()),
            "subjects must name every category and the unknown one"
        );
        ensure!(
            self.subjects.values().all(|words| !words.trim().is_empty()),
            "every subject needs words"
        );
        ensure!(
            self.account_labels.keys().copied().eq(Line::ALL),
            "account_labels must name every line"
        );
        for action in AccountAction::ALL {
            ensure!(
                self.account_steps.contains_key(&action) != action.is_own(),
                "account_steps must have words for {action:?} only when it is checked"
            );
        }
        Ok(())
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
        for category in PERMISSIONS.vocabulary.subjects() {
            let missing = with(&|subjects| drop(subjects.remove(&category)));
            assert!(missing.is_err(), "{category} is missing");
            let empty = with(&|subjects| drop(subjects.insert(category.clone(), " ".to_owned())));
            assert!(empty.is_err(), "{category} is empty");
        }
        let extra = with(&|subjects| drop(subjects.insert("nothing".to_owned(), "x".to_owned())));
        assert!(extra.is_err());
    }
}
