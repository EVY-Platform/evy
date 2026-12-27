//! The address and the model I choose: which are used, and what a change of them does.

use std::sync::MutexGuard;

use async_trait::async_trait;
use evy_contracts::os::Os;
use evy_contracts::parts::{REPAIR_TEXT, SubCheck};
use evy_contracts::runtime_names::ModelBinding;
use evy_host::api::TurnStage;
use evy_host::api::model::{Found, ModelPair};
use evy_host::config::Environment;
use evy_host::engine::scripts::{ModelScripts, ToolScript};
use evy_host::engine::{CheckFault, Checked, PartChecks};
use evy_host::store::settings_keys;

use super::*;
use crate::pausing::{Model, stage};
use crate::steer::reader;

/// The pair of the fixture, on another computer.
pub(crate) fn elsewhere() -> ModelPair {
    ModelPair {
        address: FX.model_change.remote.clone(),
        model: FX.model_change.model.clone(),
    }
}

/// The pair of a host that nothing was changed of.
fn packaged() -> ModelPair {
    let settings = Settings::defaults();
    ModelPair {
        address: settings.model().ollama().base(),
        model: settings.model().base().to_owned(),
    }
}

/// The servers whose address I can name.
#[derive(Default)]
struct Servers(Mutex<There>);

#[derive(Default)]
struct There {
    models: BTreeMap<String, Vec<String>>,
    /// What the full check of a model finds at an address. It passes at any other.
    faults: BTreeMap<String, CheckFault>,
    /// What is asked at the address next waits for this, and then finds what was so as it was asked.
    held: Vec<(String, oneshot::Receiver<()>)>,
    /// The addresses whose models were listed.
    listed: Vec<String>,
}

impl Servers {
    fn there(&self) -> MutexGuard<'_, There> {
        self.0.lock().unwrap()
    }

    fn has(&self, address: &str, models: &[&str]) {
        let models = models.iter().map(|model| (*model).to_owned()).collect();
        self.there().models.insert(address.to_owned(), models);
    }

    /// The full check of a model at `address` fails for `failure` from now on.
    fn fails(&self, address: &str, failure: ModelFailure) {
        let fault = CheckFault::Model(failure);
        self.there().faults.insert(address.to_owned(), fault);
    }

    /// The next full check or list at `address` ends when the test says so.
    fn hold(&self, address: &str) -> oneshot::Sender<()> {
        let (end, ended) = oneshot::channel();
        self.there().held.push((address.to_owned(), ended));
        end
    }

    async fn wait_at(&self, address: &str) {
        let held = {
            let held = &mut self.there().held;
            let at = held.iter().position(|(of, _)| of == address);
            at.map(|at| held.remove(at))
        };
        if let Some((_, ended)) = held {
            ended.await.unwrap();
        }
    }
}

#[async_trait]
impl PartChecks for Servers {
    async fn look(&self, _of: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        Ok(Vec::new())
    }

    async fn check(&self, of: &Checked) -> Result<(), CheckFault> {
        let Checked::EvysModel(target) = of else {
            return Ok(());
        };
        self.wait_at(&target.address).await;
        let fault = self.there().faults.get(&target.address).cloned();
        fault.map_or(Ok(()), Err)
    }

    async fn models(&self, address: &str) -> Result<Vec<String>, CheckFault> {
        let models = {
            let mut there = self.there();
            there.listed.push(address.to_owned());
            there.models.get(address).cloned()
        };
        self.wait_at(address).await;
        models.ok_or_else(|| ModelFailure::silent(address).into())
    }
}

/// A computer, and the servers I can choose from there.
struct Choice {
    computer: Computer,
    servers: Arc<Servers>,
}

impl Choice {
    fn new() -> Choice {
        Choice {
            computer: Computer::new(),
            servers: Arc::default(),
        }
    }

    fn fakes(&self) -> &Fakes {
        &self.computer.host.fakes
    }

    fn opts(&self) -> Opts {
        Opts {
            checks: Some(self.servers.clone()),
            ..Opts::default()
        }
    }

    async fn start(&self) -> Host {
        self.start_with(EngineHooks::default()).await
    }

    async fn start_with(&self, hooks: EngineHooks) -> Host {
        let opts = Opts {
            hooks,
            ..self.opts()
        };
        Box::pin(self.computer.start_with(opts)).await
    }

    /// What each profile names.
    fn profiles(&self) -> [ModelBinding; 2] {
        [self.fakes().pi.model(), self.fakes().hermes.model()]
    }

    async fn end(&self, mut host: Host) {
        host.shutdown().await;
        self.computer.host.assert_intact();
    }
}

/// Whether both of `profiles` name `pair`.
fn name(profiles: &[ModelBinding; 2], pair: &ModelPair) -> bool {
    profiles.iter().all(|named| {
        let address = named.address.as_deref().unwrap_or_default();
        named.model == pair.model && address.starts_with(&pair.address)
    })
}

impl Host {
    /// EVY does not update an agent it does not use until I say so.
    async fn asks_for_the_update_of_hermes(&mut self) {
        self.wait_tool("hermes", |tool| tool.update == UpdateState::Available)
            .await;
        self.change_tool("hermes", ToolAction::Update);
    }

    /// The list for `address`, once it is there.
    async fn lists(&mut self, address: &str) -> Found {
        self.send(Command::ListModels {
            address: address.to_owned(),
        });
        let snap = self
            .wait_snap("the models", |s| {
                (s.model_use.listed.as_ref())
                    .is_some_and(|l| l.address == address && l.found != Found::Asking)
            })
            .await;
        let listed = snap.model_use.listed.unwrap();
        if matches!(listed.found, Found::Models { .. }) {
            assert_eq!(
                listed.elsewhere.as_deref(),
                address.strip_prefix("https://")
            );
        }
        listed.found
    }

    fn choose(&self, pair: &ModelPair) {
        self.send(Command::ChangeModel(pair.clone()));
    }

    /// `pair` is used, and the agent runs on it.
    async fn uses(&mut self, pair: &ModelPair) -> HostSnapshot {
        self.wait_snap("the new pair", |s| {
            s.model_use.pair == *pair
                && s.model_use.change.is_none()
                && s.runtime.state == RuntimeState::Ready
                && s.blocked.is_none()
        })
        .await
    }

    /// Why the pair I chose is not used.
    async fn refuses(&mut self) -> String {
        let failed = |s: &HostSnapshot| s.model_use.change.as_ref()?.failed.clone();
        let snap = self.wait_snap("why not", |s| failed(s).is_some()).await;
        failed(&snap).unwrap()
    }

    fn saved_pair(&self) -> Option<ModelPair> {
        let saved = self
            .store
            .get_setting(settings_keys::model_pair())
            .unwrap()?;
        Some(serde_json::from_str(&saved).unwrap())
    }
}

#[tokio::test]
async fn a_set_variable_wins_and_fixes_the_field() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    assert_eq!(host.snap().model_use.pair, packaged());
    let saved = elsewhere();
    let written = serde_json::to_string(&saved).unwrap();
    (host
        .store
        .set_setting(settings_keys::model_pair(), &written))
    .unwrap();
    host.shutdown().await;

    let case = &FX.model_change;
    let (named, address) = ("evy-test/named:1b", case.other_remote.as_str());
    let (model, url) = (case.variable.as_str(), case.address_variable.as_str());
    for variables in [vec![], vec![(model, named)], vec![(url, address)]] {
        let settings = Settings::resolve(&Environment::from_pairs(variables.clone())).unwrap();
        let opts = Opts {
            settings: Some(settings),
            ..Opts::default()
        };
        let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
        host.wait_ready(RuntimeKind::Pi).await;
        let snap = host.snap();
        let shown = |variable| {
            let set = variables.iter().find(|(name, _)| *name == variable);
            set.map(|(name, value)| (*name, (*value).to_owned()))
        };
        let (by_model, by_url) = (shown(model), shown(url));
        assert_eq!(
            snap.model_use.set_by.model,
            by_model.as_ref().map(|by| by.0)
        );
        assert_eq!(
            snap.model_use.set_by.address,
            by_url.as_ref().map(|by| by.0)
        );
        let used = ModelPair {
            address: by_url.map_or(saved.address.clone(), |by| by.1),
            model: by_model.map_or(saved.model.clone(), |by| by.1),
        };
        assert_eq!(snap.model_use.pair, used);
        // On another computer the model itself is called, by EVY and by a profile it writes.
        let evys = snap.runtime.other_model.unwrap().evys;
        assert_eq!(evys.model, used.model);
        assert!(evys.address.unwrap().starts_with(&used.address));
        host.shutdown().await;
    }
}

/// A variable is of this start of EVY, whatever the form of another window says.
#[tokio::test]
async fn a_set_variable_wins_over_what_i_choose() {
    let case = &FX.model_change;
    let (address, model) = (case.other_remote.as_str(), "evy-test/named:1b");
    let by_address = (case.address_variable.as_str(), address);
    let by_model = (case.variable.as_str(), model);
    for variables in [vec![by_address], vec![by_model], vec![by_address, by_model]] {
        let choice = Choice::new();
        let settings = Settings::resolve(&Environment::from_pairs(variables.clone())).unwrap();
        let opts = Opts {
            settings: Some(settings),
            ..choice.opts()
        };
        let mut host = Box::pin(choice.computer.start_with(opts)).await;
        let set = |by| variables.contains(&by);
        let mut used = elsewhere();
        if set(by_address) {
            address.clone_into(&mut used.address);
        }
        if set(by_model) {
            model.clone_into(&mut used.model);
        }
        let refused = host.snap().model_use.no_pair_change;
        host.choose(&elsewhere());
        if variables.len() == 2 {
            let texts = &REPAIR_TEXT.model.no_change;
            let both = [("address", by_address.0), ("model", by_model.0)];
            assert_eq!(refused, Some(fill(&texts.set_by, &both)));
            host.prompt(None, &FX.prompts.probe).await.ok();
            assert_eq!(host.saved_pair(), None);
        } else {
            assert_eq!(refused, None);
            waits::until("the pair", TIMING.timeout(), || host.saved_pair().is_some()).await;
            assert_eq!(host.uses(&used).await.model_use.pair, used);
        }
        choice.end(host).await;
    }
}

#[tokio::test]
async fn an_address_lists_its_models_and_preselects_evys_default() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let case = &FX.model_change;
    let default_for = |os| Settings::defaults_for(os).model().base().to_owned();
    let here = Os::current().unwrap();
    let others = Os::ALL.into_iter().find(|os| *os != here).unwrap();
    let (ours, theirs) = (default_for(here), default_for(others));

    // A server of another system has its own default. With both, this computer's is proposed.
    for (address, there, proposed) in [
        (
            &case.remote,
            vec![case.model.as_str(), &theirs],
            Some(&theirs),
        ),
        (&case.other_remote, vec![&theirs, &ours], Some(&ours)),
    ] {
        choice.servers.has(address, &there);
        let Found::Models {
            models,
            defaults,
            proposed: one,
        } = host.lists(address).await
        else {
            panic!("no models at {address}");
        };
        assert_eq!(models, there);
        assert_eq!(one.as_ref(), proposed);
        assert!(!defaults.contains(&case.model) && defaults.contains(&theirs));
    }

    // Here EVY's copies are the models they are made from.
    let used = packaged();
    let copy = Settings::defaults().model().id().to_owned();
    let mark = |name: &str| json!({ "name": name, "digest": name });
    let copies = json!([{ "copy": mark(&copy), "from": mark(&used.model) }]).to_string();
    host.store.set_setting("model_copies", &copies).unwrap();
    choice
        .servers
        .has(&used.address, &[&case.model, &used.model, &copy]);
    let Found::Models {
        models, proposed, ..
    } = host.lists(&used.address).await
    else {
        panic!("no models here");
    };
    assert_eq!(models, [case.model.clone(), used.model.clone()]);
    assert_eq!(proposed, Some(used.model));
    choice.end(host).await;
}

/// I name another address before the first one answered.
#[tokio::test]
async fn a_late_list_of_the_address_before_is_dropped() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let case = &FX.model_change;
    let addresses = [&case.remote, &case.other_remote];
    let [first, second] = addresses.map(|address| {
        choice.servers.has(address, &[address]);
        let end = choice.servers.hold(address);
        host.send(Command::ListModels {
            address: address.clone(),
        });
        end
    });
    let asked = || choice.servers.there().listed.len() == 2;
    wait_until("both are asked", asked).await;
    first.send(()).unwrap();
    waits::never("the late list was shown", || {
        let listed = host.snap().model_use.listed;
        listed.is_some_and(|l| l.address != case.other_remote || l.found != Found::Asking)
    })
    .await;
    second.send(()).unwrap();
    let snap = host
        .wait_snap("the models", |s| {
            (s.model_use.listed.as_ref()).is_some_and(|l| l.found != Found::Asking)
        })
        .await;
    let Found::Models { models, .. } = snap.model_use.listed.unwrap().found else {
        panic!("no models at the second");
    };
    assert_eq!(models, std::slice::from_ref(&case.other_remote));
    choice.end(host).await;
}

/// The address I type goes through the same gate as the one of a variable: nothing is sent to one that
/// is not of this computer and not https.
#[tokio::test]
async fn an_address_that_is_not_https_is_asked_nothing() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let plain = FX.model_change.remote.replace("https", "http");
    let Found::Failed(why) = host.lists(&plain).await else {
        panic!("{plain} was asked");
    };
    assert!(why.starts_with("The address must use https"), "{why}");
    let wanted = ModelPair {
        address: plain,
        model: FX.model_change.model.clone(),
    };
    host.choose(&wanted);
    assert_eq!(host.refuses().await, why);
    assert_eq!(host.snap().blocked, None);
    assert!(choice.servers.there().listed.is_empty());
    assert_eq!(host.saved_pair(), None);
    choice.end(host).await;
}

#[tokio::test]
async fn a_pair_is_saved_only_after_the_full_check() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let wanted = elsewhere();
    let before = choice.profiles();
    let end = choice.servers.hold(&wanted.address);
    host.choose(&wanted);
    // Nothing starts meanwhile, and nothing was changed yet.
    let next = message(&new_id(), &FX.prompts.probe);
    assert_eq!(host.held(&next).await, Blocked::ChangingModel);
    let snap = host.snap();
    assert_eq!(snap.model_use.pair, packaged());
    assert!(snap.no_switch.is_some() && snap.model_use.no_pair_change.is_some());
    assert_eq!(host.saved_pair(), None);
    assert_eq!(choice.profiles(), before);
    assert_eq!(choice.computer.model.steps(), []);

    end.send(()).unwrap();
    host.uses(&wanted).await;
    assert_eq!(host.saved_pair(), Some(wanted.clone()));
    assert_eq!(choice.computer.model.steps(), [ModelStep::Rebind]);
    assert_eq!(
        choice.computer.model.status().borrow().endpoint,
        wanted.address
    );
    host.echoes_next(&next).await;
    host.shutdown().await;

    // It is still the one after a restart.
    let host = choice.start().await;
    assert_eq!(host.snap().model_use.pair, wanted);
    assert_eq!(host.snap().runtime.other_model, None);
    choice.end(host).await;
}

/// EVY gave up on the model here, which is over with the change.
#[tokio::test]
async fn a_model_that_works_takes_the_place_of_one_that_does_not() {
    let choice = Choice::new();
    let small = ModelFailure::ContextTooSmall {
        got: 32_768,
        want: 65_536,
    };
    choice.servers.fails(&packaged().address, small);
    let mut host = choice.computer.start_broken(choice.opts()).await;
    host.wait_snap("what EVY says of it", |s| {
        !s.messages.is_empty() && s.model_use.no_pair_change.is_none()
    })
    .await;
    let [chosen, used] = [(); 2].map(|()| choice.servers.hold(&elsewhere().address));
    host.choose(&elsewhere());
    chosen.send(()).unwrap();
    let snap = host
        .wait_snap("the new pair", |s| s.model_use.pair == elsewhere())
        .await;
    assert_eq!(snap.messages, [], "they are of the model before it");
    used.send(()).unwrap();
    host.uses(&elsewhere()).await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(host.snap().messages, []);
    choice.end(host).await;
}

/// The update of a tool that nothing uses now holds nothing up, but it ends before its tools are others.
#[tokio::test]
async fn a_pair_that_works_is_used_once_the_tool_that_changes_is_done() {
    let choice = Choice::new();
    let hermes = choice.computer.hermes();
    let mut host = choice.start().await;
    hermes.publish(NEW);
    let gate = hermes.hold_updates();
    host.first_check();
    host.asks_for_the_update_of_hermes().await;
    wait_until("the update", || hermes.updates() == 1).await;
    host.choose(&elsewhere());
    waits::never("the pair was used", || choice.fakes().pi.writes() > 0).await;
    gate.notify_one();
    host.uses(&elsewhere()).await;
    choice.end(host).await;
}

#[tokio::test]
async fn an_update_i_asked_for_during_the_check_is_made_after_the_change() {
    let choice = Choice::new();
    let folder = choice.computer.host.dir.parent().unwrap().to_owned();
    let tools = choice.computer.tools.clone();
    let hooks = EngineHooks {
        tools: Some(ToolScript(Arc::new(move |_: &HostConfig| {
            FakeTool::manager(&folder, &tools)
        }))),
        ..EngineHooks::default()
    };
    let hermes = choice.computer.hermes();
    let mut host = choice.start_with(hooks).await;
    hermes.publish(NEW);
    hermes.fail_updates(Some(FakeFailure::WentBack));
    host.first_check();
    host.asks_for_the_update_of_hermes().await;
    host.failed("hermes").await;
    hermes.fail_updates(None);
    let end = choice.servers.hold(&elsewhere().address);
    host.choose(&elsewhere());
    host.wait_snap("the check", |s| s.blocked == Some(Blocked::ChangingModel))
        .await;
    host.change_tool("hermes", ToolAction::Update);
    host.held_then_withdrawn().await;
    assert_eq!(hermes.updates(), 1, "nothing changes during the check");
    end.send(()).unwrap();
    host.uses(&elsewhere()).await;
    host.updated("hermes").await;
    choice.end(host).await;
}

#[tokio::test]
async fn quitting_during_the_check_changes_nothing() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let before = choice.profiles();
    let end = choice.servers.hold(&elsewhere().address);
    host.choose(&elsewhere());
    host.wait_snap("the check", |s| s.blocked == Some(Blocked::ChangingModel))
        .await;
    host.shutdown().await;
    assert!(end.is_closed(), "the check goes on");
    assert_eq!(choice.profiles(), before);
    assert_eq!(host.saved_pair(), None);
    choice.computer.host.assert_intact();
}

/// Both models may be of one server, which answers one question at a time: beside another the answers
/// of the one I chose would be late.
#[tokio::test]
async fn the_check_of_the_model_in_use_makes_way_for_the_one_of_my_choice() {
    let choice = Choice::new();
    let in_use = choice.servers.hold(&packaged().address);
    let mut host = Host::start(
        &choice.computer.host.dir,
        &choice.computer.host.fakes,
        choice.opts(),
    );
    host.wait_snap("I can choose", |s| {
        s.runtime.state == RuntimeState::Ready && s.model_use.no_pair_change.is_none()
    })
    .await;
    wait_until("the check of the model in use", || {
        choice.servers.there().held.is_empty()
    })
    .await;
    let end = choice.servers.hold(&elsewhere().address);
    host.choose(&elsewhere());
    wait_until("the one in use is not asked", || in_use.is_closed()).await;
    assert!(!end.is_closed());
    // The one in use is the one to check again when mine is not used.
    choice
        .servers
        .fails(&elsewhere().address, ModelFailure::silent("it"));
    end.send(()).unwrap();
    host.refuses().await;
    host.wait_snap("the model in use", |s| s.blocked.is_none())
        .await;
    choice.end(host).await;
}

#[tokio::test]
async fn a_remote_model_with_a_small_context_fails_with_that_reason() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let wanted = elsewhere();
    let small = ModelFailure::ContextTooSmall {
        got: 32_768,
        want: 65_536,
    };
    choice.servers.fails(&wanted.address, small.clone());
    let before = choice.profiles();
    host.choose(&wanted);
    let why = host.refuses().await;
    assert_eq!(why, small.text());
    assert!(why.contains("32,768"), "{why}");
    let snap = host.snap();
    assert_eq!((snap.model_use.pair, snap.blocked), (packaged(), None));
    assert_eq!(host.saved_pair(), None);
    assert_eq!(choice.profiles(), before);
    assert_eq!(choice.fakes().pi.starts(), 1);
    host.prompt(None, &FX.prompts.probe).await.ok();
    // I choose anew, so nothing is said of the last one.
    choice.servers.has(&wanted.address, &[&wanted.model]);
    host.lists(&wanted.address).await;
    assert_eq!(host.snap().model_use.change, None);
    choice.end(host).await;
}

#[tokio::test]
async fn a_change_writes_both_profiles_once_and_says_what_it_replaces() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    // I edited a profile since EVY read it.
    let mine = ModelBinding {
        model: FX.model_change.model.clone(),
        ..choice.fakes().hermes.model()
    };
    choice.fakes().hermes.name_model(mine.clone());
    let wanted = ModelPair {
        address: FX.model_change.other_remote.clone(),
        ..elsewhere()
    };
    choice.servers.has(&wanted.address, &[&wanted.model]);
    host.lists(&wanted.address).await;
    let replaced = host.snap().model_use.profiles;
    let [pi, _] = choice.profiles();
    // The path the agents call is not of the address.
    let at = |named: ModelBinding, address: &str| ModelBinding {
        address: Some(address.to_owned()),
        ..named
    };
    let pi = at(pi, &packaged().address);
    let mine = at(mine, &packaged().address);
    assert_eq!(
        replaced,
        BTreeMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, mine)])
    );

    host.choose(&wanted);
    let snap = host.uses(&wanted).await;
    assert!(name(&choice.profiles(), &wanted), "{:?}", choice.profiles());
    assert!(snap.model_use.others.is_empty());
    let (pi, hermes) = (&choice.fakes().pi, &choice.fakes().hermes);
    assert_eq!((pi.writes(), hermes.writes()), (1, 1));
    assert_eq!((pi.starts(), hermes.starts()), (2, 0));
    host.shutdown().await;

    // They are mine again: the next start writes nothing.
    let host = choice.start().await;
    assert_eq!((pi.writes(), hermes.writes()), (1, 1));
    choice.end(host).await;
}

#[tokio::test]
async fn a_failed_second_profile_write_puts_the_first_back() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let before = choice.profiles();
    choice.fakes().hermes.fail_next_write();
    host.choose(&elsewhere());
    let why = host.refuses().await;
    assert!(why.starts_with("EVY changed nothing"), "{why}");
    assert_eq!(choice.profiles(), before);
    assert_eq!(host.saved_pair(), None);
    assert_eq!(host.snap().model_use.pair, packaged());
    assert_eq!(choice.fakes().pi.starts(), 1);
    choice.end(host).await;
}

#[tokio::test]
async fn a_pair_that_cannot_be_saved_puts_both_profiles_back_and_stops_evy() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    let before = choice.profiles();
    let db = store_file(&choice.computer.host, StartPart::ChatStore);
    let _fault = WriteFault::on(&db, "settings", &[Write::Insert]);
    host.choose(&elsewhere());
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(choice.fakes().pi.writes(), 1);
    assert_eq!(choice.profiles(), before);
}

#[tokio::test]
async fn changing_only_the_address_starts_the_agent_again_on_a_new_session() {
    let choice = Choice::new();
    let mut host = choice.start().await;
    host.choose(&elsewhere());
    host.uses(&elsewhere()).await;
    let conv = host.plant().await;
    let session = host.row(&conv, RuntimeKind::Pi).session_id;
    let moved = ModelPair {
        address: FX.model_change.other_remote.clone(),
        ..elsewhere()
    };
    let starts = choice.fakes().pi.starts();
    host.choose(&moved);
    host.uses(&moved).await;
    assert_eq!(choice.fakes().pi.starts(), starts + 1);
    host.prompt(Some(&conv), &FX.recall.code.ask).await.ok();
    assert_ne!(host.row(&conv, RuntimeKind::Pi).session_id, session);
    choice.end(host).await;
}

#[tokio::test]
async fn the_model_can_be_changed_while_a_task_is_paused_and_the_task_carries_on() {
    let choice = Choice::new();
    let pi = &choice.fakes().pi;
    pi.hold_turns().unwrap();
    let mut host = choice.start().await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let running = host.snap().model_use.no_pair_change;
    assert_eq!(running, Some(REPAIR_TEXT.model.no_change.running.clone()));
    Model(choice.computer.model.clone()).breaks();
    host.paused(&chat).await;
    host.wait_snap("the next launch", |s| {
        s.runtime.state == RuntimeState::Ready
    })
    .await;

    let end = choice.servers.hold(&elsewhere().address);
    host.choose(&elsewhere());
    host.wait_snap("the check", |s| s.blocked == Some(Blocked::ChangingModel))
        .await;
    // The old model works again, which does not let the task go on in between.
    Model(choice.computer.model.clone()).works();
    host.wait_snap("the old model", |s| s.model.state == ModelState::Ready)
        .await;
    assert_eq!(stage(&host.snap(), &chat), Some(TurnStage::Paused));
    end.send(()).unwrap();
    host.goes_on(&chat).await;
    let snap = host.snap();
    assert_eq!(snap.model_use.pair, elsewhere());
    assert_eq!(snap.runtime.other_model, None);
    // The chat of the model before it is not gone on with: a new one gets my message.
    wait_until("the agent has the task again", || pi.prompted().len() == 2).await;
    let sessions = pi.prompted();
    assert_ne!(sessions[0], sessions[1]);
    pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    let reply = reply.ok();
    assert!(
        reply.ends_with(&FAKE.replies.echo(&FX.prompts.long)),
        "{reply}"
    );
    assert_eq!(host.turn_ids(&chat).len(), 1);
    choice.end(host).await;
}

/// A page the model is asked to name: the address of the server that is asked, and where its answer
/// goes.
type Page = (String, oneshot::Sender<String>);

/// A namer at `address` whose every answer the test gives.
fn held_pages(address: &str, asks: &mpsc::UnboundedSender<Page>) -> PageScript {
    let (address, asks) = (address.to_owned(), asks.clone());
    Arc::new(move |_page: &str, _title: Option<&str>| {
        let (reply, answer) = oneshot::channel();
        asks.send((address.clone(), reply)).unwrap();
        Box::pin(async move { answer.await.ok() })
    })
}

/// A host whose Pi keeps its turns open and whose namers, of the first model and of each after it, the
/// test answers for.
async fn naming(choice: &Choice) -> (Host, mpsc::UnboundedReceiver<Page>) {
    choice.fakes().pi.hold_turns().unwrap();
    let (asks, asked) = mpsc::unbounded_channel();
    let first = held_pages(&packaged().address, &asks);
    let models = ModelScripts(Arc::new(move |settings: &Settings| {
        let address = settings.model().ollama().base();
        let steer = reader("now").0.unwrap();
        (neutral_intent(), held_pages(&address, &asks), steer)
    }));
    let opts = Opts {
        pages: Some(first),
        hooks: EngineHooks {
            models: Some(models),
            ..EngineHooks::default()
        },
        ..choice.opts()
    };
    let host = Box::pin(choice.computer.start_with(opts)).await;
    (host, asked)
}

/// The next page that is to be named, by the model of the server at `address`.
async fn page_for(
    asked: &mut mpsc::UnboundedReceiver<Page>,
    address: &str,
) -> oneshot::Sender<String> {
    let next = timeout(TIMING.timeout(), asked.recv()).await;
    let (of, answer) = next.expect("no page was to be named in time").unwrap();
    assert_eq!(of, address);
    answer
}

#[tokio::test]
async fn a_change_of_pair_rebuilds_the_three_clients() {
    let choice = Choice::new();
    choice.fakes().pi.hold_turns().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let models = ModelScripts(Arc::new(move |settings: &Settings| {
        let address = settings.model().ollama().base();
        let note = |what: &'static str| {
            let (seen, address) = (seen.clone(), address.clone());
            move || seen.lock().unwrap().push((what, address.clone()))
        };
        let (reads, names, steers) = (note("request"), note("page"), note("message"));
        let intent: IntentScript = Arc::new(move |text| {
            reads();
            neutral_intent()(text)
        });
        let pages: PageScript = Arc::new(move |page: &str, title: Option<&str>| {
            names();
            (scripted_pages().0)(page, title)
        });
        let steer: SteerScript = Arc::new(move |task: &str, message: &str| {
            steers();
            (reader("now").0.unwrap())(task, message)
        });
        (intent, pages, steer)
    }));
    let hooks = EngineHooks {
        models: Some(models),
        ..EngineHooks::default()
    };
    let mut host = choice.start_with(hooks).await;
    host.choose(&elsewhere());
    host.uses(&elsewhere()).await;
    let request = &FX.approvals.intents["prohibited_taxes"];
    let (chat, hook) = host.streaming_request(request).await;
    hook.run("public", call("public_page")).await;
    host.send_message(&message(&chat, &FX.prompts.probe));
    host.wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    let there = elsewhere().address;
    assert_eq!(
        *asked.lock().unwrap(),
        ["request", "page", "message"].map(|what| (what, there.clone()))
    );
    assert!(host.stop(&chat).await.cancelled);
    choice.end(host).await;
}

#[tokio::test]
async fn a_late_reply_from_the_old_address_is_dropped() {
    let choice = Choice::new();
    let (mut host, mut asked) = naming(&choice).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let before = hook.ask("before", call("public_page"));
    let old = page_for(&mut asked, &packaged().address).await;
    assert!(host.stop(&chat).await.cancelled);
    before.await.unwrap();

    host.choose(&elsewhere());
    host.uses(&elsewhere()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let after = hook.ask("after", call("public_page"));
    let new = page_for(&mut asked, &elsewhere().address).await;
    // By the old answer the step needs nothing, by the new one it needs me.
    old.send("travel".to_owned()).unwrap();
    waits::never("the step was decided by the old answer", || {
        after.is_finished()
    })
    .await;
    new.send("banking".to_owned()).unwrap();
    let question = host.questions(1).await;
    assert_eq!(question.risk, ApprovalRisk::High);
    assert!(host.stop(&chat).await.cancelled);
    after.await.unwrap();
    choice.end(host).await;
}

#[tokio::test]
async fn page_names_are_forgotten_on_a_change() {
    let choice = Choice::new();
    let (mut host, mut asked) = naming(&choice).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let first = hook.ask("first", call("public_page"));
    let named = page_for(&mut asked, &packaged().address).await;
    named.send("travel".to_owned()).unwrap();
    assert!(allowed(&first.await.unwrap().unwrap()));
    // It is asked once, as long as the model is the same.
    let again = hook.ask("again", call("public_page"));
    assert!(allowed(&again.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);

    host.choose(&elsewhere());
    host.uses(&elsewhere()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let anew = hook.ask("anew", call("public_page"));
    let named = page_for(&mut asked, &elsewhere().address).await;
    named.send("travel".to_owned()).unwrap();
    assert!(allowed(&anew.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);
    choice.end(host).await;
}

/// The server on another computer is no tool of this one, and nothing here fixes it.
#[tokio::test]
async fn the_tools_and_the_fixes_follow_the_pair() {
    let choice = Choice::new();
    let folder = choice.computer.host.dir.parent().unwrap().to_owned();
    let elsewhere_only = ["node", "pi"].map(|tool| choice.computer.shared(tool).clone());
    let make = move |config: &HostConfig| {
        assert_eq!(config.settings.model().ollama().base(), elsewhere().address);
        FakeTool::manager(&folder, &elsewhere_only)
    };
    let hooks = EngineHooks {
        tools: Some(ToolScript(Arc::new(make))),
        ..EngineHooks::default()
    };
    let mut host = choice.start_with(hooks).await;
    let shown = |s: &HostSnapshot| s.tools.iter().any(|tool| tool.tool == "ollama");
    assert!(shown(&host.snap()));
    host.choose(&elsewhere());
    let snap = host.uses(&elsewhere()).await;
    assert!(!shown(&snap));
    let parts = snap.parts.iter().map(|part| part.id);
    assert!(!parts.collect::<Vec<_>>().contains(&PartId::Ollama));

    let silent = ModelFailure::silent(&elsewhere().address);
    let failed = ModelState::Failed(silent.clone());
    choice.computer.model.say(|s| s.state = failed);
    let told = host
        .wait_snap("what EVY says of it", |s| !s.messages.is_empty())
        .await;
    let why = fill(&REPAIR_TEXT.fix.elsewhere, &[("reason", &silent.text())]);
    assert!(told.messages[0].text.contains(&why), "{:?}", told.messages);
    host.shutdown().await;
}

/// Its own questions go to the pair, and the chat stays where I chose it.
#[tokio::test]
async fn agents_that_chat_with_claude_are_left_as_they_are() {
    let choice = Choice::new();
    let env = Environment::from_pairs([("EVY_CHAT_MODEL", "claude")]);
    let opts = Opts {
        settings: Some(Settings::resolve(&env).unwrap()),
        ..choice.opts()
    };
    let mut host = Box::pin(choice.computer.start_with(opts)).await;
    let snap = host.snap();
    let claude = snap.runtime.model.as_ref().map(|named| &named.model);
    assert_eq!(snap.model_use.chat.as_ref(), claude);
    let pi = &choice.fakes().pi;
    let before = (choice.profiles(), pi.starts());
    host.choose(&elsewhere());
    host.uses(&elsewhere()).await;
    assert_eq!(host.saved_pair(), Some(elsewhere()));
    assert_eq!((choice.profiles(), pi.starts()), before);
    choice.end(host).await;
}
