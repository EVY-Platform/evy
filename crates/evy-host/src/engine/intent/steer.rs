//! Whether a message the owner sends during a task is about that task: the question, the reading
//! and `config/contracts/steer.json`, the versioned prompt and reply schema the local model gets.
//!
//! Only a clear [`SteerAbout::Now`] may change the task in hand. Interrupting a task wrongly costs
//! more than waiting, so whatever fails reads as [`SteerAbout::Unsure`].

use std::sync::LazyLock;

use anyhow::{Result, ensure};
use async_trait::async_trait;
use evy_contracts::{fill, load, placeholders};
use serde::Deserialize;

use super::contract::{Chat, IntentOptions, IntentRoles, options_in_shared_context};
use super::{Failure, Unavailable};

evy_contracts::wire_enum! {
    /// What a message sent during a task is about.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub(crate) enum SteerAbout {
        /// It corrects, narrows, redirects or adds a detail to the task in hand.
        Now => "now",
        /// It is a request of its own, or says to wait.
        Later => "later",
        Unsure => "unsure",
    }
}

/// The owner's own words only: nothing from the agent's reply or its tools.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SteerQuestion {
    /// The message that started the task in hand.
    pub task: String,
    /// The message sent while it runs.
    pub message: String,
}

/// The owner's words stay out of logs.
impl std::fmt::Debug for SteerQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteerQuestion").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteerReading {
    pub about: SteerAbout,
    /// Why the model gave no answer, when `about` is unsure for that reason. The code is all that
    /// may be logged.
    pub failure: Option<Failure>,
}

impl From<Result<SteerAbout, Failure>> for SteerReading {
    fn from(answer: Result<SteerAbout, Failure>) -> SteerReading {
        match answer {
            Ok(about) => SteerReading {
                about,
                failure: None,
            },
            Err(failure) => SteerReading {
                about: SteerAbout::Unsure,
                failure: Some(failure),
            },
        }
    }
}

/// Reads one message sent during a task. It has no error: a reading that failed is unsure.
#[async_trait]
pub(crate) trait SteerReader: Send + Sync {
    async fn read(&self, question: SteerQuestion) -> SteerReading;
}

#[async_trait]
impl SteerReader for Unavailable {
    async fn read(&self, _question: SteerQuestion) -> SteerReading {
        Err(Failure::Unreachable).into()
    }
}

const STEER_JSON: &str = include_str!("../../../../../config/contracts/steer.json");
pub(crate) static STEER: LazyLock<SteerContract> = LazyLock::new(|| {
    load(
        ("config/contracts/steer.json", STEER_JSON),
        SteerContract::validate,
    )
});

/// `config/contracts/steer.json`. The schema offers exactly the words of [`SteerAbout`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SteerContract {
    pub prompt_version: String,
    pub schema_version: String,
    pub stream: bool,
    pub think: bool,
    /// The context is intent extraction's, so a reading never reloads the shared model.
    #[serde(deserialize_with = "options_in_shared_context")]
    pub options: IntentOptions,
    pub roles: IntentRoles,
    pub system: Vec<String>,
    pub user: SteerUser,
    pub schema: serde_json::Value,
}

/// How the user turn is laid out: the message that started the task, then the new message.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SteerUser {
    pub task: String,
    pub message: String,
    pub separator: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SteerReply {
    pub about: SteerAbout,
}

impl SteerContract {
    pub(crate) fn chat(&self) -> Chat<'_> {
        Chat {
            roles: &self.roles,
            system: &self.system,
            stream: self.stream,
            think: self.think,
            schema: &self.schema,
            options: &self.options,
        }
    }

    /// Both messages verbatim, each as its own section.
    pub(crate) fn user_turn(&self, question: &SteerQuestion) -> String {
        [
            fill(&self.user.task, &[("text", &question.task)]),
            fill(&self.user.message, &[("text", &question.message)]),
        ]
        .join(&self.user.separator)
    }

    fn validate(&self) -> Result<()> {
        let chat = self.chat();
        chat.validate(
            "steer reading",
            [&self.prompt_version, &self.schema_version],
        )?;
        placeholders(&self.user.task, &["text"])?;
        placeholders(&self.user.message, &["text"])?;
        let words = SteerAbout::ALL.map(|about| about.as_str().to_owned());
        ensure!(
            chat.schema_enum("/properties/about/enum")? == words.into(),
            "the steer schema must offer exactly now, later and unsure"
        );
        Ok(())
    }
}
