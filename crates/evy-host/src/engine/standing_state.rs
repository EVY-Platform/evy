//! The agent that EVY uses while the one I chose does not work, as it is saved, and what is known of mine
//! meanwhile. [`super::standing_in`] acts on it.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use evy_contracts::parts::StandIn;
use evy_contracts::runtime_names::RuntimeKind;

use crate::store::{Store, settings_keys};

/// The subject of the message about it, whose one button is to try my agent again.
pub(super) const STANDING_IN: &str = "standing_in";
pub(super) const TRY_MINE: &str = "try_mine";

/// Each program my agent runs from, with its version.
pub(super) type Copies = Vec<(PathBuf, Option<String>)>;

#[derive(Default)]
pub(super) struct Standing {
    agent: Option<StandIn>,
    /// My agent is to be tried again.
    pub(super) looks: bool,
    /// My agent passed: EVY returns to it once nothing runs.
    pub(super) returns: bool,
    /// The copies of my agent that do not work. `None`: not looked at yet.
    pub(super) seen: Option<Copies>,
}

impl Standing {
    /// What the store has of it. An agent does not stand in for itself: I `selected` it since.
    pub(super) fn open(store: &Store, selected: RuntimeKind) -> Result<Standing> {
        let saved = store.get_setting(settings_keys::standing_in())?;
        let agent = (saved.map(|saved| serde_json::from_str::<StandIn>(&saved)))
            .transpose()
            .context("reading which agent EVY uses")?;
        Ok(Standing {
            agent: agent.filter(|other| other.agent != selected),
            ..Standing::default()
        })
    }

    pub(super) fn agent(&self) -> Option<&StandIn> {
        self.agent.as_ref()
    }

    /// Another agent stands in for `kind`.
    pub(super) fn is_for(&self, kind: RuntimeKind) -> bool {
        self.agent.as_ref().is_some_and(|other| other.agent != kind)
    }

    /// Saves that `agent` stands in from now on, or that none does.
    pub(super) fn set(&mut self, store: &Store, agent: Option<StandIn>) -> Result<()> {
        let key = settings_keys::standing_in();
        match &agent {
            Some(agent) => store.set_setting(key, &serde_json::to_string(agent)?)?,
            None => store.remove_setting(key)?,
        }
        *self = Standing {
            agent,
            ..Standing::default()
        };
        Ok(())
    }

    /// Saves why my agent does not work now.
    pub(super) fn set_reason(&mut self, store: &Store, reason: String) -> Result<()> {
        let Some(agent) = self.agent.clone() else {
            return Ok(());
        };
        let seen = self.seen.take();
        self.set(store, Some(StandIn { reason, ..agent }))?;
        self.seen = seen;
        Ok(())
    }

    /// My agent is tried again, when another stands in for it.
    pub(super) fn look_again(&mut self) {
        self.looks = self.agent.is_some();
    }
}
