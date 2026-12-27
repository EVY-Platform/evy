//! The address and the model I choose. EVY lists the models at an address, and uses a pair once the
//! full check of it passed: both profiles are written, the pair is saved, and from then on EVY's own
//! questions, its model manager, its fixes and the agent are of the new one, without a restart of EVY.

use std::sync::Arc;

use evy_contracts::fill;
use evy_contracts::parts::{PartId, REPAIR_TEXT};

use super::checks::{CheckFault, Checked};
use super::fixes_state::{Mend, Target};
use super::health::target_of;
use super::model_change::Written;
use super::pair_state::{Change, ChangeOf, PairMsg, Stage, Works};
use super::tools_state::Tools;
use super::turn_state::AbortOnDrop;
use super::{Core, Exit, Runtime, TaskMsg, model_fixes};
use crate::api::model::{Found, ListedModels, ModelPair, PairChange};
use crate::api::{StartFailure, StartPart, StoreName};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin, parse_ollama_origin};
use crate::config::{Component, ModelSettings, default_models};
use crate::model::answers::same_model;
use crate::model::copy;
use crate::runtime::profiles;
use crate::store::settings_keys;

impl Core {
    /// I named an address: the models of its server are listed, and the profiles are read, for what a
    /// change would replace. I choose anew, so why the last pair is not used is not said any longer.
    pub(super) fn list_models(&mut self, typed: &str) {
        self.read_profiles();
        self.choosing.listing = None;
        let failed = |change: &mut PairChange| change.failed.is_some();
        self.snap.model_use.change.take_if(failed);
        let mut listed = ListedModels {
            asked: typed.to_owned(),
            address: typed.trim().to_owned(),
            elsewhere: None,
            found: Found::Asking,
        };
        let origin = match self.address_of(typed) {
            Ok(origin) => origin,
            Err(why) => {
                listed.found = Found::Failed(why);
                self.snap.model_use.listed = Some(listed);
                return;
            }
        };
        let op = self.next_op();
        let (checks, address) = (self.health.checks.clone(), origin.base());
        listed.address.clone_from(&address);
        listed.elsewhere = origin.other_computer();
        self.snap.model_use.listed = Some(listed);
        self.choosing.listing = Some((op, origin));
        let listed = move |result| TaskMsg::Pair(PairMsg::Listed { op, result });
        let work = async move {
            let models = checks.models(&address).await;
            listed(models.map_err(|fault| fault.reason()))
        };
        self.spawn_task(work, move |panic| {
            listed(Err(CheckFault::Broke(panic).reason()))
        });
    }

    /// The server at the address I typed, or the one of the variable that names it.
    fn address_of(&self, typed: &str) -> Result<OllamaOrigin, String> {
        let model = self.config.settings.model();
        if model.set_by().address.is_some() {
            return Ok(model.ollama().clone());
        }
        let name = &REPAIR_TEXT.model.address;
        parse_ollama_origin(name, typed.trim()).map_err(|e| format!("{e:#}"))
    }

    /// The models of a server as I choose from them, and the one EVY proposes: the one in use, or else
    /// EVY's default for this computer, or for another.
    fn found_models(
        &self,
        origin: &OllamaOrigin,
        mut models: Vec<String>,
    ) -> anyhow::Result<Found> {
        let current = self.config.settings.model();
        if origin.management() == OllamaManagement::Local {
            // Each copy EVY made is a model that is listed too.
            let copies = copy::names(&self.store)?;
            models.retain(|model| !copies.iter().any(|copy| same_model(copy, model)));
        }
        let named = |id: &str| models.iter().find(|model| same_model(id, model)).cloned();
        let used = (current.ollama() == origin).then(|| named(current.base()));
        let defaults: Vec<String> = default_models().filter_map(named).collect();
        Ok(Found::Models {
            proposed: used.flatten().or_else(|| defaults.first().cloned()),
            defaults,
            models,
        })
    }

    /// Why no other pair can be used now, in the words I read. One that does not work is no reason: that
    /// is what the change is for.
    pub(super) fn no_pair_change(&self) -> Option<String> {
        let texts = &REPAIR_TEXT.model.no_change;
        let set_by = self.config.settings.model().set_by();
        if let (Some(address), Some(model)) = (set_by.address, set_by.model) {
            let values = [("address", address), ("model", model)];
            return Some(fill(&texts.set_by, &values));
        }
        (self.agents_are_busy())
            .or_else(|| self.fixes_the_model().then(|| texts.getting_ready.clone()))
    }

    /// A fix of the model or of its server goes on.
    pub(super) fn fixes_the_model(&self) -> bool {
        [PartId::Ollama, PartId::LocalModel]
            .map(Target::Part)
            .iter()
            .any(|part| self.fixes.mend(part).is_some_and(Mend::goes_on))
    }

    /// I choose `wanted`: its full check begins, and it is used when it passes.
    pub(super) fn change_pair(&mut self, wanted: ModelPair) {
        if let Some(why) = self.no_pair_change() {
            let line = format!("change of the model refused: {why}");
            self.log.warn(Component::Engine, line);
            return;
        }
        let origin = match self.address_of(&wanted.address) {
            Ok(origin) => origin,
            Err(why) => return self.show_change(wanted, Some(why)),
        };
        let current = self.config.settings.model();
        let base = match current.set_by().model {
            Some(_) => current.base().to_owned(),
            None => wanted.model.trim().to_owned(),
        };
        let model = current.clone().with_pair(origin, base);
        let line = format!("checking {} at {}", model.base(), model.ollama().base());
        self.log.info(Component::Engine, line);
        self.show_change(ModelPair::of(&model), None);
        let op = self.next_op();
        let (manager, checks) = (self.model.clone(), self.health.checks.clone());
        let limit = self.model_check_limit();
        let checked = move |result: Result<_, CheckFault>| {
            let result = result.map_err(|fault| fault.reason());
            TaskMsg::Pair(PairMsg::Checked { op, result })
        };
        let work = async move {
            let check = async {
                let called = manager.callable(&model).await?;
                let model = model.with_copy(&called);
                checks.check(&Checked::EvysModel(target_of(&model))).await?;
                Ok(Works::Pair(Box::new(model)))
            };
            let ended = tokio::time::timeout(limit, check).await;
            checked(ended.unwrap_or(Err(CheckFault::Late)))
        };
        let task = self.spawn_task(work, move |panic| checked(Err(CheckFault::Broke(panic))));
        let stage = Stage::Checking {
            _check: AbortOnDrop(task),
        };
        let of = ChangeOf::Pair;
        self.choosing.change = Some(Change { op, of, stage });
    }

    fn show_change(&mut self, pair: ModelPair, failed: Option<String>) {
        self.snap.model_use.change = Some(PairChange { pair, failed });
    }

    /// The pair I chose is not used, for `why`. The one before it stays.
    fn change_failed(&mut self, why: String) {
        self.log.warn(
            Component::Engine,
            format!("the model I chose is not used: {why}"),
        );
        if let Some(change) = &mut self.snap.model_use.change {
            change.failed = Some(why);
        }
    }

    pub(super) fn on_pair(&mut self, msg: PairMsg) {
        match msg {
            PairMsg::Listed { op, result } => {
                let Some((_, origin)) = self.choosing.listing.take_if(|(its, _)| *its == op) else {
                    return;
                };
                let found = match result.map(|models| self.found_models(&origin, models)) {
                    Ok(Ok(found)) => found,
                    Ok(Err(e)) => return self.store_failed(StoreName::Chat, &e),
                    Err(why) => Found::Failed(why),
                };
                if let Some(listed) = &mut self.snap.model_use.listed {
                    listed.found = found;
                }
            }
            PairMsg::Checked { op, result } => {
                let Some(change) = self.choosing.checking(op) else {
                    return;
                };
                match result {
                    Ok(works) => change.stage = Stage::Checked(works),
                    Err(why) => {
                        let of = change.of;
                        self.choosing.change = None;
                        match of {
                            ChangeOf::Pair => self.change_failed(why),
                            ChangeOf::Source => self.source_failed(why),
                        }
                    }
                }
            }
            PairMsg::Step { op, step } => {
                if self.choosing.checking(op).is_some()
                    && let Some(change) = &mut self.snap.sources.change
                {
                    change.step = Some(step);
                }
            }
        }
    }

    /// Uses what I chose and whose check passed, once nothing it would cut off runs. Called after every input.
    pub(super) fn use_checked_pair(&mut self) {
        let starting = matches!(self.runtime, Runtime::Starting { .. });
        if self.closing.is_some() || starting || self.tools.changes_one() {
            return;
        }
        match self.choosing.take_checked() {
            Some(Works::Pair(model)) => self.use_pair(*model),
            Some(Works::Source(layer, source)) => self.use_source(layer, source),
            None => {}
        }
    }

    /// Both profiles name `model`, then it is saved, then all of EVY follows. A write that fails leaves
    /// the profiles as they were and the pair before it in use. Agents that chat with another source are
    /// left as they are.
    fn use_pair(&mut self, model: ModelSettings) {
        let chats = !profiles::chats_with_claude(&model);
        let named = match chats.then(|| self.write_profiles(&model)).transpose() {
            Ok(named) => named,
            Err(why) => return self.change_failed(why),
        };
        let pair = ModelPair::of(&model);
        let saved = (serde_json::to_string(&pair).map_err(anyhow::Error::from))
            .and_then(|text| self.store.set_setting(settings_keys::model_pair(), &text));
        if let Err(e) = saved {
            for told in named.into_iter().flat_map(Written::put_back) {
                self.log.error(Component::Engine, told);
            }
            return self.store_failed(StoreName::Chat, &e);
        }
        self.log.info(
            Component::Engine,
            format!("using {} at {} now", pair.model, pair.address),
        );
        self.use_model(model);
        self.approvals.forget_pages();
        if let Err(e) = self.follow_pair() {
            let failure = StartFailure::new(StartPart::Host, &e);
            return self.end(Exit::Failed(failure));
        }
        self.snap.model_use.change = None;
        self.snap.model_use.failed = None;
        if chats {
            self.restart_by_me();
        }
    }

    /// What manages, fixes and checks the model does so for the pair of the settings from now on.
    fn follow_pair(&mut self) -> anyhow::Result<()> {
        self.model.rebind(&self.config)?;
        if self.model_rx.is_some() {
            let mut status = self.model.status();
            self.snap.model = status.borrow_and_update().clone();
            self.model_rx = Some(status);
        }
        let parts = [PartId::Ollama, PartId::LocalModel];
        for part in parts {
            self.drop_mend(&Target::Part(part));
            self.check_anew(part);
        }
        let model = self.config.settings.model();
        let own = model_fixes::fixes(&self.model, &self.model_failure, model);
        self.fixes.replace(&parts, own, &self.hooks);
        if let Some(make) = &self.makers.tools {
            let manager = Arc::new(make(&self.config)?);
            let first_check = self.tools.check_at.unwrap_or_else(|| self.clock.now());
            let known = self.store.tool_updates()?;
            (self.tools).follow(Tools::new(Some(manager), &known, first_check));
        }
        Ok(())
    }
}
