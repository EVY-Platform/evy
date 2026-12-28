//! What the engine tells the owner in its own words, from `config/contracts/approval-text.json`:
//! the questions of a check, and how a turn or a runtime EVY stopped ended.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use evy_contracts::{fill, load};
use serde::Deserialize;

use crate::engine::facts::accounts::Step;
use crate::engine::facts::contract::{Argument, IdOf, Line, TOOL_FACTS, ToolRule, google_tools};
use crate::engine::policy::table::{EffectKind, PERMISSIONS};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalText {
    pub questions: Questions,
    pub native: NativeTexts,
    pub choices: ChoiceLabels,
    pub remember_explanation: String,
    pub clipped_explanation: String,
    pub labels: FactLabels,
    pub accounts: AccountTexts,
    pub account_steps: AccountSteps,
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

/// What went wrong with the Google account.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountTexts {
    /// With `{reason}`, as `not_removed`.
    pub not_connected: String,
    pub not_removed: String,
    /// Google did not end the sign-in of `{account}`.
    pub still_at_google: String,
    /// With `{agent}` and `{reason}`.
    pub not_written: String,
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
    pub overwrite: QuestionText,
    pub access: QuestionText,
    pub action: QuestionText,
    /// A step in my Google account, with its `{step}`.
    pub account: QuestionText,
}

/// A step in my Google account, in my words.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountSteps {
    pub labels: BTreeMap<Line, String>,
    /// By tool.
    pub steps: BTreeMap<String, AccountStep>,
    /// What Google calls something, and what I would.
    pub values: BTreeMap<Line, BTreeMap<String, String>>,
    /// In the place of a value that is empty, as when a step clears a field.
    pub empty: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountStep {
    pub alone: String,
    /// When it reaches others, with `{people}`: their addresses, as their names are what others say.
    pub reaching: Option<String>,
}

impl AccountSteps {
    /// What `step`, a call of `tool`, does.
    pub(super) fn words(&self, tool: &str, step: &Step) -> String {
        let texts = &self.steps[tool];
        let people: Vec<&str> = step.people.iter().map(|p| p.address.as_str()).collect();
        match &texts.reaching {
            Some(reaching) if !people.is_empty() => {
                fill(reaching, &[("people", &people.join(", "))])
            }
            _ => texts.alone.clone(),
        }
    }

    /// The label and the value of each line of `step`.
    pub(super) fn lines<'a>(&'a self, step: &'a Step) -> impl Iterator<Item = (&'a str, &'a str)> {
        step.lines.iter().map(|(line, value)| {
            let known = self.values.get(line).and_then(|values| values.get(value));
            let value = if value.is_empty() { &self.empty } else { value };
            (self.labels[line].as_str(), known.unwrap_or(value).as_str())
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.labels.keys().eq(&Line::ALL),
            "every line of a step in an account needs a label"
        );
        ensure!(
            self.steps.keys().eq(google_tools()),
            "every tool of an account needs words, and no other"
        );
        for (tool, texts) in &self.steps {
            let Some(ToolRule::Account(rule)) = TOOL_FACTS.account_tools.get(tool) else {
                bail!("{tool} has no rule");
            };
            let reaches = rule.effect != EffectKind::Read
                && rule.arguments.values().any(|argument| {
                    matches!(
                        argument,
                        Argument::Reaches(_) | Argument::ActsOn(IdOf::Event)
                    )
                });
            ensure!(
                reaches == texts.reaching.is_some(),
                "{tool} needs words for a step that reaches others exactly when it can"
            );
        }
        Ok(())
    }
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
    /// In its place for a question of Google's that EVY has no answer to.
    pub google: String,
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

/// Why the classifier is not working.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Unchecked {
    /// Why the classifier failed during a task, with `{reason}`.
    pub failed_twice: String,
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
        self.account_steps.validate()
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
