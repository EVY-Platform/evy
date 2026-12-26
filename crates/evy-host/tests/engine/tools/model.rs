//! Which model EVY calls, and what follows when that changes.

use evy_host::engine::scripts::ModelScripts;

use super::*;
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
