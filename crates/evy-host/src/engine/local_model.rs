//! When the engine has the model server managed, and which model it calls.

use std::sync::Arc;

use evy_contracts::runtime_names::ModelBinding;

use super::Core;
use crate::api::OtherModel;
use crate::config::{ModelSettings, Settings};
use crate::runtime::profiles;

impl Core {
    /// Another model has the name EVY's copy was to have, so the copy has another: EVY's calls and
    /// each new profile name that one from now on.
    pub(super) fn follow_copy(&mut self) {
        let was = self.config.settings.model();
        let model = was.clone().with_copy(&self.snap.model.model);
        if model != *was {
            self.use_model(model);
        }
    }

    fn use_model(&mut self, model: ModelSettings) {
        let was = profiles::binding(self.kind, self.config.settings.model());
        for adapter in self.adapters.values() {
            adapter.use_model(&model);
        }
        let settings = Settings::clone(&self.config.settings).with_model(model);
        self.config.settings = Arc::new(settings);
        if let Some(make) = &self.clients {
            let clients = make(&self.config.settings);
            self.approvals.ask(clients.intent, clients.pages);
            self.steer_reader = clients.steer;
        }
        if self.conn().is_some() {
            let other = self.snap.runtime.other_model.take();
            self.note_model(&other.map_or(was, |other| other.agents));
        }
        self.read_profiles();
    }

    /// Shows the model of the running agent when it is not EVY's.
    pub(super) fn note_model(&mut self, agents: &ModelBinding) {
        let evys = profiles::binding(self.kind, self.config.settings.model());
        self.snap.runtime.other_model = (evys != *agents).then(|| OtherModel {
            agents: agents.clone(),
            evys,
        });
    }

    /// Starts the model manager, once: for the first runtime that accepts its settings.
    pub(super) fn start_model(&mut self) {
        if self.model_rx.is_some() {
            return;
        }
        self.model.report_to(self.failures_tx.clone());
        self.model.start(self.log.clone());
        let mut model = self.model.status();
        self.snap.model = model.borrow_and_update().clone();
        self.model_rx = Some(model);
    }
}
