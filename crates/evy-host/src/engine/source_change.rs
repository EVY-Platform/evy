//! Where each use of a model gets its answers, as I choose it in the app. EVY makes sure that Claude
//! works for that use, then saves the choice and follows it, without a restart of EVY. The source before
//! it stays when Claude does not work. The local model is a part that always has to work.

use evy_contracts::answers::{Layer, Source};
use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;

use super::checks::{CheckFault, Checked};
use super::fixes_state::Target;
use super::pair_state::{Change, ChangeOf, PairMsg, Stage, Works};
use super::turn_state::AbortOnDrop;
use super::{Core, TaskMsg};
use crate::api::StoreName;
use crate::api::model::SourceChange;
use crate::channel;
use crate::config::Component;
use crate::config::claude;
use crate::deps::progress::ProgressSink;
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
            step: None,
            failed: None,
        });
        let op = self.next_op();
        let asks_claude_code = source == Source::Claude
            && (layer != Layer::Chat || model.layers().use_claude_code(self.kind));
        let claude = asks_claude_code.then(|| self.health.checks.clone());
        let limit = self.check_limit(PartId::Claude);
        let agent = (layer == Layer::Chat).then(|| self.adapter(self.kind));
        let tasks = self.tasks_tx.clone();
        let progress = ProgressSink::new(move |step| {
            channel::tell(&tasks, TaskMsg::Pair(PairMsg::Step { op, step }));
        });
        let checked = move |result| TaskMsg::Pair(PairMsg::Checked { op, result });
        let work = async move {
            let look = async {
                if let Some(checks) = claude {
                    let answered =
                        tokio::time::timeout(limit, checks.check(&Checked::Claude)).await;
                    (answered.unwrap_or(Err(CheckFault::Late))).map_err(|fault| fault.reason())?;
                }
                // Each command it runs has a limit of its own.
                if let Some(agent) = agent {
                    let reached = agent.ensure_reach(&model, &progress).await;
                    reached.map_err(|e| format!("{e:#}"))?;
                }
                Ok(Works::Source(layer, source))
            };
            checked(look.await)
        };
        let task = self.spawn_task(work, move |panic| {
            checked(Err(CheckFault::Broke(panic).reason()))
        });
        self.choosing.change = Some(Change {
            op,
            of: ChangeOf::Source,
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

    /// Saves the choice, then all of EVY follows it. For the chat both profiles name its model: a write
    /// that fails leaves them as they were and takes the choice back. The choice is saved first, as a
    /// start puts what was chosen in the profiles that do not name it yet.
    pub(super) fn use_source(&mut self, layer: Layer, source: Source) {
        let current = self.config.settings.model();
        let before = current.layers().source(layer);
        let model = current.clone().with_source(layer, source);
        if let Err(e) = claude::save(&self.config.data_dir, layer, source) {
            return self.source_failed(format!("{e:#}"));
        }
        let chat = layer == Layer::Chat;
        if chat {
            if let Err(why) = self.write_profiles(&model) {
                let unsaved = claude::save(&self.config.data_dir, layer, before).err();
                let unsaved = unsaved.map(|e| format!("{e:#}"));
                let told: Vec<String> = [why].into_iter().chain(unsaved).collect();
                return self.source_failed(told.join(" "));
            }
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
        if source == Source::Claude {
            self.drop_mend(&Target::Part(PartId::Claude));
            self.check_anew(PartId::Claude);
        }
        self.snap.sources.change = None;
        if chat {
            // Why it did not work was of the source before this one.
            self.health.failed_agents.remove(&self.other_agent());
            self.standing.look_again();
            self.restart_by_me();
        }
    }
}
