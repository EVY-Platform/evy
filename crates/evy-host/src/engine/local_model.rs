//! When the engine has the model server managed, and which model it calls.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use evy_contracts::runtime_names::ModelBinding;

use super::Core;
use super::intent::provider;
use crate::api::OtherModel;
use crate::api::model::ModelPair;
use crate::config::endpoints::parse_ollama_origin;
use crate::config::{ModelSettings, Settings};
use crate::model::copy;
use crate::runtime::profiles;
use crate::store::{Store, settings_keys};

/// `settings` with the pair I saved, where no variable names either, and with EVY's copy by the name
/// it has on this computer.
pub(super) fn with_saved_pair(settings: &Arc<Settings>, store: &Store) -> Result<Arc<Settings>> {
    let mut model = settings.model().clone();
    let set_by = model.set_by();
    if let Some(saved) = saved_pair(store)? {
        let ollama = match set_by.address {
            Some(_) => model.ollama().clone(),
            None => parse_ollama_origin("the saved address", &saved.address)?,
        };
        let base = match set_by.model {
            Some(_) => model.base().to_owned(),
            None => saved.model,
        };
        model = model.with_pair(ollama, base);
    }
    if let Some(name) = copy::last_name(store, model.base())? {
        model = model.with_copy(&name);
    }
    Ok(Arc::new(Settings::clone(settings).with_model(model)))
}

fn saved_pair(store: &Store) -> Result<Option<ModelPair>> {
    let key = settings_keys::model_pair();
    let Some(text) = store.get_setting(key)? else {
        return Ok(None);
    };
    serde_json::from_str(&text).with_context(|| format!("reading the setting {key}"))
}
use evy_contracts::answers::Layer;
use evy_contracts::parts::PartId;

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

    pub(super) fn use_model(&mut self, model: ModelSettings) {
        let was = profiles::binding(self.kind, self.config.settings.model());
        for adapter in self.adapters.values() {
            adapter.use_model(&model);
        }
        let settings = Settings::clone(&self.config.settings).with_model(model);
        self.config.settings = Arc::new(settings);
        self.snap.model_use.show(self.config.settings.model());
        self.snap.sources.show(self.config.settings.model());
        if let Some(make) = &self.makers.clients {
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

    /// The part that answers `layer`, one of the host's own questions.
    pub(super) fn part_of(&self, layer: Layer) -> PartId {
        provider::part_of(self.config.settings.model().layers().source(layer))
    }
}
