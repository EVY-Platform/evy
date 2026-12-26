//! A change of the model of the agents: both profiles are written once, or neither, and the running
//! agent starts again on it.

use std::collections::BTreeMap;

use evy_contracts::fill;
use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;

use super::fixes_state::{Mend, Target};
use super::switch_state::Held;
use super::{Core, Runtime};
use crate::api::ModelState;
use crate::config::{Component, ModelSettings, server_of};
use crate::runtime::{PutBack, profiles};

impl Core {
    /// What the profile of each agent names now, and which of them is another model than EVY's.
    pub(super) fn read_profiles(&mut self) {
        let mut profiles = BTreeMap::new();
        for kind in RuntimeKind::ALL {
            match self.adapter(kind).named_model() {
                Ok(Some(named)) => drop(profiles.insert(kind, named)),
                Ok(None) => {}
                // The agent does not start on such a profile, and says why.
                Err(e) => self
                    .log
                    .warn(kind.as_str(), format!("its model is not known: {e:#}")),
            }
        }
        let evys = |kind| profiles::binding(kind, self.config.settings.model());
        let mut others = profiles.clone();
        others.retain(|kind, named| *named != evys(*kind));
        self.snap.model_use.others = others;
        for address in (profiles.values_mut()).filter_map(|named| named.address.as_mut()) {
            *address = server_of(address).to_owned();
        }
        self.snap.model_use.profiles = profiles;
    }

    /// Why no agent can be started again now, in the words I read. A paused task is no reason: it goes on
    /// with the new model.
    pub(super) fn agents_are_busy(&self) -> Option<String> {
        let texts = &REPAIR_TEXT.model.no_change;
        if self.closing.is_some() {
            return Some(texts.closing.clone());
        }
        match self.held_by() {
            Some(Held::Switch(s)) => {
                return Some(fill(&texts.switching, &[("agent", s.to.display_name())]));
            }
            Some(Held::Update(tool)) => return Some(fill(&texts.updating, &[("tool", tool)])),
            Some(Held::Model) => return Some(texts.changing.clone()),
            None => {}
        }
        if self.turn.as_ref().is_some_and(|turn| !turn.paused()) {
            return Some(texts.running.clone());
        }
        let agent = Target::Part(PartId::agent(self.kind));
        let fixed = (self.fixes.mend(&agent)).is_some_and(Mend::goes_on);
        (fixed || matches!(self.runtime, Runtime::Starting { .. }))
            .then(|| texts.getting_ready.clone())
    }

    /// Why the agents cannot be given EVY's model now, in the words I read.
    pub(super) fn no_model_change(&self) -> Option<String> {
        let works = self.snap.model.state == ModelState::Ready;
        let not_working = || REPAIR_TEXT.model.no_change.not_working.clone();
        (self.agents_are_busy()).or_else(|| (!works).then(not_working))
    }

    /// I press the button that gives the agents EVY's model.
    pub(super) fn use_evys_model(&mut self) {
        if let Some(why) = self.no_model_change() {
            let line = format!("change of the agents' model refused: {why}");
            self.log.warn(Component::Engine, line);
            return;
        }
        let model = self.config.settings.model().clone();
        let written = self.write_profiles(&model);
        self.read_profiles();
        self.snap.model_use.failed = match written {
            Ok(written) => {
                self.log.info(
                    Component::Engine,
                    format!("the profiles of the agents name {} now", model.id()),
                );
                self.begin_on(&written);
                None
            }
            Err(why) => Some(why),
        };
    }

    /// The running agent starts again on the profile that was `written`.
    pub(super) fn begin_on(&mut self, written: &Written) {
        if written.changed_agent {
            self.leave_own_chat();
        }
        self.restart_by_me();
    }

    /// Writes `model` in both profiles. When one fails, the one before it is put back, and why is
    /// returned in the words I read.
    pub(super) fn write_profiles(&self, model: &ModelSettings) -> Result<Written, String> {
        let before = self.adapter(self.kind).named_model().ok().flatten();
        let mut written = Written {
            profiles: Vec::new(),
            changed_agent: before != Some(profiles::binding(self.kind, model)),
        };
        for kind in RuntimeKind::ALL {
            match self.adapter(kind).write_model(model) {
                Ok(put_back) => written.profiles.push((kind, put_back)),
                Err(e) => {
                    let mut told = vec![of_profile(&REPAIR_TEXT.model.not_written, kind, &e)];
                    told.extend(written.put_back());
                    let why = told.join(" ");
                    self.log.error(Component::Engine, why.clone());
                    return Err(why);
                }
            }
        }
        Ok(written)
    }
}

/// Both profiles as they were written.
pub(super) struct Written {
    profiles: Vec<(RuntimeKind, PutBack)>,
    /// The agent in use had another model until then.
    changed_agent: bool,
}

impl Written {
    /// Undoes it, and says which profile could not be put back.
    pub(super) fn put_back(self) -> Vec<String> {
        let failed = |(kind, put_back): (RuntimeKind, PutBack)| {
            let e = put_back().err()?;
            Some(of_profile(&REPAIR_TEXT.model.not_put_back, kind, &e))
        };
        self.profiles.into_iter().filter_map(failed).collect()
    }
}

fn of_profile(text: &str, kind: RuntimeKind, error: &anyhow::Error) -> String {
    let (agent, reason) = (kind.display_name(), format!("{error:#}"));
    fill(text, &[("agent", agent), ("reason", &reason)])
}
