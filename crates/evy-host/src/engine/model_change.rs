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
use crate::config::{Component, ModelSettings};
use crate::runtime::{PutBack, profiles};

impl Core {
    /// Which agents name another model than EVY's, from their profiles as they are now.
    pub(super) fn read_profiles(&mut self) {
        let mut others = BTreeMap::new();
        for kind in RuntimeKind::ALL {
            match self.adapter(kind).named_model() {
                Ok(Some(named))
                    if named != profiles::binding(kind, self.config.settings.model()) =>
                {
                    others.insert(kind, named);
                }
                Ok(_) => {}
                // The agent does not start on such a profile, and says why.
                Err(e) => self
                    .log
                    .warn(kind.as_str(), format!("its model is not known: {e:#}")),
            }
        }
        self.snap.model_use.others = others;
    }

    /// Why the model of the agents cannot be changed now, in the words I read. A paused task is no
    /// reason: it goes on with the new model.
    pub(super) fn no_model_change(&self) -> Option<String> {
        let texts = &REPAIR_TEXT.model.no_change;
        if self.closing.is_some() {
            return Some(texts.closing.clone());
        }
        match self.held_by() {
            Some(Held::Switch(s)) => {
                return Some(fill(&texts.switching, &[("agent", s.to.display_name())]));
            }
            Some(Held::Update(tool)) => return Some(fill(&texts.updating, &[("tool", tool)])),
            None => {}
        }
        if self.turn.as_ref().is_some_and(|turn| !turn.paused()) {
            return Some(texts.running.clone());
        }
        let agent = Target::Part(PartId::agent(self.kind));
        let fixed = (self.fixes.mend(&agent)).is_some_and(Mend::goes_on);
        if fixed || matches!(self.runtime, Runtime::Starting { .. }) {
            return Some(texts.getting_ready.clone());
        }
        (self.snap.model.state != ModelState::Ready).then(|| texts.not_working.clone())
    }

    /// I press the button that gives the agents EVY's model.
    pub(super) fn use_evys_model(&mut self) {
        if let Some(why) = self.no_model_change() {
            let line = format!("change of the agents' model refused: {why}");
            self.log.warn(Component::Engine, line);
            return;
        }
        let model = self.config.settings.model().clone();
        self.snap.model_use.failed = self.write_profiles(&model).err();
        self.read_profiles();
        if self.snap.model_use.failed.is_none() {
            self.log.info(
                Component::Engine,
                format!("the profiles of the agents name {} now", model.id()),
            );
            self.restart_by_me();
        }
    }

    /// Writes `model` in both profiles. When one fails, the one before it is put back, and why is
    /// returned in the words I read.
    fn write_profiles(&self, model: &ModelSettings) -> Result<(), String> {
        let texts = &REPAIR_TEXT.model;
        let mut written: Vec<(RuntimeKind, PutBack)> = Vec::new();
        for kind in RuntimeKind::ALL {
            match self.adapter(kind).write_model(model) {
                Ok(put_back) => written.push((kind, put_back)),
                Err(e) => {
                    let mut told = vec![of_profile(&texts.not_written, kind, &e)];
                    for (kind, put_back) in written {
                        told.extend(
                            put_back()
                                .err()
                                .map(|e| of_profile(&texts.not_put_back, kind, &e)),
                        );
                    }
                    let why = told.join(" ");
                    self.log.error(Component::Engine, why.clone());
                    return Err(why);
                }
            }
        }
        Ok(())
    }
}

fn of_profile(text: &str, kind: RuntimeKind, error: &anyhow::Error) -> String {
    let (agent, reason) = (kind.display_name(), format!("{error:#}"));
    fill(text, &[("agent", agent), ("reason", &reason)])
}
