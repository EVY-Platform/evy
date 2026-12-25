//! The window while EVY has not started, and the drafts it saves: the `start` section of `config/desktop.json`.
//! Templates name their placeholders in braces.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::{fill, placeholders};
use evy_host::api::{StartCause, StartFailure, StartPart, StoreName};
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
    /// What to do without a home folder.
    pub no_home: String,
    pub actions: StartActions,
    pub fresh: FreshStarts,
}

/// Starting without a store that does not open.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshStarts {
    pub chat: FreshStart,
    pub permissions: FreshStart,
}

impl FreshStarts {
    pub fn of(&self, store: StoreName) -> &FreshStart {
        match store {
            StoreName::Chat => &self.chat,
            StoreName::Permissions => &self.permissions,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshStart {
    /// The button, which asks first, and the one that does it.
    pub action: String,
    pub question: String,
    /// `{file}`: the name of the file that is moved aside.
    pub effect: String,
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
    /// `{saved}`: the choice that names no agent.
    pub agent_choice: String,
    pub sync: String,
    pub host: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartActions {
    pub try_again: String,
    /// `{agent}`, for each when the saved one is neither.
    pub choose: String,
    pub copy: String,
    /// The same button, once it copied.
    pub copied: String,
    pub cancel: String,
}

impl StartTitles {
    pub fn of(&self, failure: &StartFailure) -> String {
        let title = match failure.part {
            StartPart::Settings => &self.settings,
            StartPart::DataFolder => &self.data_folder,
            StartPart::InUse => &self.in_use,
            StartPart::ChatStore => &self.chat_store,
            StartPart::PermissionStore => &self.permission_store,
            StartPart::AgentChoice => {
                let saved = match &failure.cause {
                    Some(StartCause::UnknownAgent(saved)) => saved,
                    _ => &failure.error,
                };
                return fill(&self.agent_choice, &[("saved", saved)]);
            }
            StartPart::Sync => &self.sync,
            StartPart::Host => &self.host,
        };
        title.clone()
    }
}

impl StartSettings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            !self.save_draft_after.is_zero(),
            "the start save draft delay must be positive"
        );
        let (titles, actions, fresh) = (&self.titles, &self.actions, &self.fresh);
        for (what, text) in [
            ("opening", &self.opening),
            ("not started", &self.not_started),
            ("not saved", &self.not_saved),
            ("settings title", &titles.settings),
            ("data folder title", &titles.data_folder),
            ("in use title", &titles.in_use),
            ("chat store title", &titles.chat_store),
            ("permission store title", &titles.permission_store),
            ("sync title", &titles.sync),
            ("host title", &titles.host),
            ("no home folder", &self.no_home),
            ("action try again", &actions.try_again),
            ("action copy", &actions.copy),
            ("action copied", &actions.copied),
            ("action cancel", &actions.cancel),
            ("new chat history action", &fresh.chat.action),
            ("new chat history question", &fresh.chat.question),
            ("no permissions action", &fresh.permissions.action),
            ("no permissions question", &fresh.permissions.question),
        ] {
            ensure!(!text.is_empty(), "the start {what} text is empty");
        }
        for (what, template, name) in [
            ("action choose", &actions.choose, "agent"),
            ("agent choice title", &titles.agent_choice, "saved"),
            ("file", &self.file, "path"),
            ("folder", &self.folder, "path"),
            ("new chat history effect", &fresh.chat.effect, "file"),
            ("no permissions effect", &fresh.permissions.effect, "file"),
        ] {
            placeholders(template, &[name]).with_context(|| format!("the start {what} text"))?;
        }
        Ok(())
    }
}
