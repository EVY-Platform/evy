//! Which model EVY calls, and what follows when that changes.

use evy_host::engine::scripts::ModelScripts;
use evy_host::runtime::profiles;

use super::*;
use crate::pausing::Model;
use crate::steer::reader;

/// Scripts that note the name of the model whose reading was asked for.
fn noting() -> (ModelScripts, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let scripts = ModelScripts(Arc::new(move |settings: &Settings| {
        let (seen, name) = (seen.clone(), settings.model().id().to_owned());
        let intent: IntentScript = Arc::new(move |text| {
            seen.lock().unwrap().push(name.clone());
            neutral_intent()(text)
        });
        (intent, scripted_pages().0, reader("now").0.unwrap())
    }));
    (scripts, asked)
}

#[tokio::test]
async fn a_copy_made_under_another_name_is_the_one_called_from_then_on() {
    let computer = Computer::new();
    computer.host.fakes.pi.hold_turns().unwrap();
    let (models, asked) = noting();
    let hooks = EngineHooks {
        models: Some(models),
        ..EngineHooks::default()
    };
    let opts = Opts {
        hooks,
        ..Opts::default()
    };
    let mut host = Box::pin(computer.start_with(opts)).await;
    assert_eq!(host.snap().runtime.other_model, None);
    let named = "evy-2-other";
    computer.model.say(|s| s.model = named.to_owned());
    let snap = host
        .wait_snap("the other name", |s| s.runtime.other_model.is_some())
        .await;
    // The profile of the agent is mine: it still names the first.
    let other = snap.runtime.other_model.unwrap();
    let settings = Settings::defaults();
    assert_eq!(other.agents.model, settings.model().id());
    assert_eq!(other.evys.model, named);
    host.wait_ready(RuntimeKind::Pi).await;
    let request = &FX.approvals.intents["prohibited_taxes"];
    let (chat, hook) = host.streaming_request(request).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(allowed(&reply), "{reply}");
    assert_eq!(*asked.lock().unwrap(), [named]);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Both profiles name the base, as those of an EVY from before the copy do.
fn name_the_base(fakes: &Fakes) -> (String, String) {
    let settings = Settings::defaults();
    let base = settings.model().clone().without_copy();
    for fake in [&fakes.pi, &fakes.hermes] {
        fake.name_model(profiles::binding(fake.kind(), &base));
    }
    (settings.model().id().to_owned(), base.id().to_owned())
}

#[tokio::test]
async fn the_button_moves_both_agents_to_the_copy_once() {
    let computer = Computer::new();
    let fakes = &computer.host.fakes;
    let (copy, base) = name_the_base(fakes);
    let mut host = Box::pin(computer.start()).await;
    let shown = host.snap().model_use;
    let named = |kind| shown.others.get(&kind).map(|named| named.model.as_str());
    assert_eq!(RuntimeKind::ALL.map(named), [Some(base.as_str()); 2]);
    assert_eq!(shown.no_change, None);
    assert_eq!((fakes.pi.writes(), fakes.hermes.writes()), (0, 0));

    // The second profile cannot be written: the first is as it was, and the agent goes on.
    fakes.hermes.fail_next_write();
    host.send(Command::UseEvysModel);
    let failed = host
        .wait_snap("the reason", |s| s.model_use.failed.is_some())
        .await;
    assert_eq!(failed.model_use.others.len(), 2);
    assert_eq!(fakes.pi.model().model, base);
    assert_eq!(fakes.pi.starts(), 1);

    let conv = host.plant().await;
    let session = host.row(&conv, RuntimeKind::Pi).session_id;
    host.send(Command::UseEvysModel);
    host.wait_snap("both on the copy", |s| s.model_use.others.is_empty())
        .await;
    waits::until("the restart", TIMING.timeout(), || fakes.pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    let snap = host.snap();
    assert_eq!(
        (snap.model_use.failed, snap.runtime.other_model),
        (None, None)
    );
    for fake in [&fakes.pi, &fakes.hermes] {
        assert_eq!(fake.model().model, copy);
    }
    assert_eq!(fakes.hermes.writes(), 1);
    host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_ne!(host.row(&conv, RuntimeKind::Pi).session_id, session);

    // Mine again: the next launch leaves what I name since.
    let mine = profiles::binding(
        RuntimeKind::Pi,
        &Settings::defaults().model().clone().without_copy(),
    );
    fakes.pi.name_model(mine);
    let writes = fakes.pi.writes();
    host.send(Command::RestartRuntime);
    host.wait_snap("my edit", |s| s.model_use.others.len() == 1)
        .await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(fakes.pi.writes(), writes);
    host.shutdown().await;
}

/// The model I name in the profile meanwhile knows nothing of the chat of the one before it.
#[tokio::test]
async fn a_paused_task_starts_again_on_a_model_that_i_named_in_the_profile() {
    let computer = Computer::new();
    let fakes = &computer.host.fakes;
    let pi = &fakes.pi;
    pi.hold_turns().unwrap();
    let mut host = Box::pin(computer.start()).await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let model = Model(computer.model.clone());
    model.breaks();
    host.paused(&chat).await;
    host.wait_snap("the next launch", |s| {
        s.runtime.state == RuntimeState::Ready
    })
    .await;

    name_the_base(fakes);
    host.send(Command::RestartRuntime);
    wait_until("the launch on my model", || pi.starts() == 3).await;
    model.works();
    host.goes_on(&chat).await;
    wait_until("the agent has the task again", || pi.prompted().len() == 2).await;
    let sessions = pi.prompted();
    assert_ne!(sessions[0], sessions[1]);
    pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.shutdown().await;
}
