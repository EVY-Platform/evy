//! Where each use of a model gets its answers, as I choose it in the app. EVY looks whether the source
//! works for that use, then saves the choice and follows it, without a restart of EVY. The one before
//! it stays when the new one does not work.

use evy_contracts::answers::{Layer, Source};
use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;

use super::checks::{CheckFault, Checked};
use super::fixes_state::Target;
use super::model_change::Written;
use super::pair_state::{Change, ChangeOf, PairMsg, Stage};
use super::turn_state::AbortOnDrop;
use super::{Core, TaskMsg};
use crate::api::StoreName;
use crate::api::model::SourceChange;
use crate::config::claude;
use crate::config::{Component, ModelSettings};
use crate::store::settings_keys;

impl Core {
    /// Why no source can be chosen now, in the words I read.
    pub(super) fn no_source_change(&self) -> Option<String> {
        let texts = &REPAIR_TEXT.model.no_change;
        (self.agents_are_busy())
            .or_else(|| self.fixes_the_model().then(|| texts.getting_ready.clone()))
    }

    /// I choose `source` for `layer`: it is looked at, and used when it works.
    pub(super) fn choose_source(&mut self, layer: Layer, source: Source) {
        let current = self.config.settings.model();
        let choices = current.layers().choices();
        let open = choices.get(&layer).is_some_and(|c| c.set_by.is_none());
        let why = if !current.layers().allows_claude() {
            Some("a release build has one source".to_owned())
        } else if !open {
            Some("a variable sets it".to_owned())
        } else {
            self.no_source_change()
        };
        if let Some(why) = why {
            let line = format!("change of what answers {} refused: {why}", layer.as_str());
            self.log.warn(Component::Engine, line);
            return;
        }
        self.snap.sources.change = None;
        if current.layers().source(layer) == source {
            return;
        }
        let model = current.clone().with_source(layer, source);
        self.snap.sources.change = Some(SourceChange {
            layer,
            source,
            failed: None,
        });
        let op = self.next_op();
        let asks_claude_code = source == Source::Claude
            && (layer != Layer::Chat || model.layers().use_claude_code(self.kind));
        let claude = asks_claude_code.then(|| self.health.checks.clone());
        let limit = self.check_limit(PartId::Claude);
        let agent = (layer == Layer::Chat).then(|| self.adapter(self.kind));
        let checked = move |result| TaskMsg::Pair(PairMsg::Checked { op, result });
        let work = async move {
            let look = async {
                if let Some(checks) = claude {
                    (checks.check(&Checked::Claude).await).map_err(|fault| fault.reason())?;
                }
                if let Some(agent) = agent {
                    (agent.check_reach(&model).await).map_err(|e| format!("{e:#}"))?;
                }
                Ok(Box::new(model))
            };
            let ended = tokio::time::timeout(limit, look).await;
            checked(ended.unwrap_or_else(|_elapsed| Err(CheckFault::Late.reason())))
        };
        let task = self.spawn_task(work, move |panic| {
            checked(Err(CheckFault::Broke(panic).reason()))
        });
        self.choosing.change = Some(Change {
            op,
            of: ChangeOf::Source(layer, source),
            stage: Stage::Checking {
                _check: AbortOnDrop(task),
            },
        });
    }

    /// What I chose is not used, for `why`. The one before it stays.
    pub(super) fn source_failed(&mut self, why: String) {
        let line = format!("the source I chose is not used: {why}");
        self.log.warn(Component::Engine, line);
        if let Some(change) = &mut self.snap.sources.change {
            change.failed = Some(why);
        }
    }

    /// Saves the choice, then all of EVY follows `model`. For the chat both profiles name it first, and
    /// a write that fails leaves them as they were.
    pub(super) fn use_source(&mut self, layer: Layer, source: Source, model: ModelSettings) {
        let chat = layer == Layer::Chat;
        let named = match chat.then(|| self.write_profiles(&model)).transpose() {
            Ok(named) => named,
            Err(why) => return self.source_failed(why),
        };
        if let Err(e) = claude::save(&self.config.data_dir, layer, source) {
            let mut why = vec![format!("{e:#}")];
            why.extend(named.into_iter().flat_map(Written::put_back));
            return self.source_failed(why.join(" "));
        }
        if chat {
            let chosen = model.layers().chat_choice();
            for kind in RuntimeKind::ALL {
                let key = settings_keys::chat_model(kind);
                if let Err(e) = self.store.set_setting(&key, &chosen) {
                    return self.store_failed(StoreName::Chat, &e);
                }
            }
        }
        let line = format!("{} answers {} now", source.as_str(), layer.as_str());
        self.log.info(Component::Engine, line);
        self.use_model(model);
        self.approvals.forget_pages();
        self.drop_mend(&Target::Part(PartId::Claude));
        self.check_anew(PartId::Claude);
        self.snap.sources.change = None;
        if chat {
            self.restart_by_me();
        }
    }
}
