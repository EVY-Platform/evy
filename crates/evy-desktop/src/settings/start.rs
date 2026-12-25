//! The window while EVY has not started, and the drafts it saves: the `start` section of `config/desktop.json`.
//! Templates name their placeholders in braces.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::placeholders;
use evy_host::api::StartPart;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartSettings {
    /// How long I have not typed when what is in the box is saved.
    #[serde(rename = "save_draft_after_ms", deserialize_with = "super::millis")]
    pub save_draft_after: Duration,
    /// Why I cannot send while EVY opens.
    pub opening: String,
    /// Why I cannot send while the start screen is up.
    pub not_started: String,
    /// The same, when drafts cannot be saved either.
    pub not_saved: String,
    pub titles: StartTitles,
    /// `{path}`, for a part that is a file.
    pub file: String,
    /// `{path}`, for the data folder and what is in it.
    pub folder: String,
    pub actions: StartActions,
}

/// The first line of the start screen, by the part that failed.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartTitles {
    pub settings: String,
    pub data_folder: String,
    pub in_use: String,
    pub chat_store: String,
    pub permission_store: String,
    pub agent_choice: String,
    pub sync: String,
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartActions {
    pub try_again: String,
    pub copy: String,
    /// The same button, once it copied.
    pub copied: String,
}

impl StartTitles {
    pub fn of(&self, part: StartPart) -> &str {
        match part {
            StartPart::Settings => &self.settings,
            StartPart::DataFolder => &self.data_folder,
            StartPart::InUse => &self.in_use,
            StartPart::ChatStore => &self.chat_store,
            StartPart::PermissionStore => &self.permission_store,
            StartPart::AgentChoice => &self.agent_choice,
            StartPart::Sync => &self.sync,
            StartPart::Host => &self.host,
        }
    }
}

impl StartSettings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            !self.save_draft_after.is_zero(),
            "the start save draft delay must be positive"
        );
        let (titles, actions) = (&self.titles, &self.actions);
        for (what, text) in [
            ("opening", &self.opening),
            ("not started", &self.not_started),
            ("not saved", &self.not_saved),
            ("settings title", &titles.settings),
            ("data folder title", &titles.data_folder),
            ("in use title", &titles.in_use),
            ("chat store title", &titles.chat_store),
            ("permission store title", &titles.permission_store),
            ("agent choice title", &titles.agent_choice),
            ("sync title", &titles.sync),
            ("host title", &titles.host),
            ("action try again", &actions.try_again),
            ("action copy", &actions.copy),
            ("action copied", &actions.copied),
        ] {
            ensure!(!text.is_empty(), "the start {what} text is empty");
        }
        for (what, template) in [("file", &self.file), ("folder", &self.folder)] {
            placeholders(template, &["path"]).with_context(|| format!("the start {what} text"))?;
        }
        Ok(())
    }
}
