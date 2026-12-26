//! Every text of the Tools panel: the `tools_panel` section of `config/desktop.json`. Templates
//! name their placeholders in braces.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::installs::ToolAction;
use evy_contracts::placeholders;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsPanelSettings {
    /// Of the panel and of the sidebar's button.
    pub title: String,
    pub check: String,
    /// `{ago}`.
    pub last_checked: String,
    pub not_checked: String,
    /// What a tool is for, by the names of the purposes in `config/dependencies.json`.
    pub purposes: BTreeMap<String, String>,
    /// What a tool without a purpose is for.
    pub needed_by_others: String,
    /// `{version}`.
    pub version: String,
    pub sources: SourceTexts,
    pub updates: UpdateTexts,
    pub activities: ActivityTexts,
    pub actions: ActionTexts,
    pub accounts: AccountTexts,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceTexts {
    pub found: String,
    pub installed_by_evy: String,
    /// The tool is not on this computer.
    pub none: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTexts {
    pub up_to_date: String,
    /// `{latest}`.
    pub available: String,
    /// `{latest}` and `{reason}`, which has no full stop.
    pub not_by_evy: String,
    pub unknown: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityTexts {
    pub waiting: String,
    pub checking: String,
    /// `{step}`.
    pub installing: String,
    /// `{step}`.
    pub updating: String,
    /// `{step}`.
    pub going_back: String,
    pub removing: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionTexts {
    pub install: String,
    pub update: String,
    pub remove: String,
    pub confirm_remove: String,
    pub cancel: String,
}

/// The part about my Google accounts. Its Remove, Confirm and Cancel are those of [`ActionTexts`].
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountTexts {
    pub title: String,
    pub purpose: String,
    /// This copy of EVY has no Google client.
    pub not_set_up: String,
    pub signed_out: String,
    /// Shown while a sign-in is under way.
    pub signing_in: String,
    pub connect: String,
    pub open_again: String,
}

impl ActionTexts {
    pub fn of(&self, action: ToolAction) -> &str {
        match action {
            ToolAction::Install => &self.install,
            ToolAction::Update => &self.update,
            ToolAction::Remove => &self.remove,
        }
    }
}

impl ToolsPanelSettings {
    pub(super) fn validate(&self) -> Result<()> {
        let (updates, activities, actions) = (&self.updates, &self.activities, &self.actions);
        let accounts = &self.accounts;
        let texts = [
            ("title", &self.title),
            ("check", &self.check),
            ("not checked", &self.not_checked),
            ("needed by others", &self.needed_by_others),
            ("source found", &self.sources.found),
            ("source installed by EVY", &self.sources.installed_by_evy),
            ("source none", &self.sources.none),
            ("update up to date", &updates.up_to_date),
            ("update unknown", &updates.unknown),
            ("activity waiting", &activities.waiting),
            ("activity checking", &activities.checking),
            ("activity removing", &activities.removing),
            ("action install", &actions.install),
            ("action update", &actions.update),
            ("action remove", &actions.remove),
            ("action confirm remove", &actions.confirm_remove),
            ("action cancel", &actions.cancel),
            ("accounts title", &accounts.title),
            ("accounts purpose", &accounts.purpose),
            ("accounts not set up", &accounts.not_set_up),
            ("accounts signed out", &accounts.signed_out),
            ("accounts signing in", &accounts.signing_in),
            ("accounts connect", &accounts.connect),
            ("accounts open again", &accounts.open_again),
        ];
        for (what, text) in texts {
            ensure!(!text.is_empty(), "the tools panel {what} text is empty");
        }
        for (purpose, text) in &self.purposes {
            ensure!(
                !text.is_empty(),
                "the tools panel purpose {purpose} text is empty"
            );
        }
        let templates: [(&str, &String, &[&str]); 7] = [
            ("last checked", &self.last_checked, &["ago"]),
            ("version", &self.version, &["version"]),
            ("update available", &updates.available, &["latest"]),
            (
                "update not by EVY",
                &updates.not_by_evy,
                &["latest", "reason"],
            ),
            ("activity installing", &activities.installing, &["step"]),
            ("activity updating", &activities.updating, &["step"]),
            ("activity going back", &activities.going_back, &["step"]),
        ];
        for (what, template, names) in templates {
            placeholders(template, names)
                .with_context(|| format!("the tools panel {what} text"))?;
        }
        Ok(())
    }
}
