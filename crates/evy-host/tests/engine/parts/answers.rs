//! Where each use of a model gets its answers, as I choose it while EVY runs.

use evy_contracts::answers::{Layer, Source};
use evy_host::config::Environment;
use evy_host::engine::scripts::ModelScripts;
use evy_host::runtime::fake::REACHING;
use evy_host::runtime::profiles;

use super::claude::{chosen, signed_out};
use super::*;
use crate::agents::standing_in_with_tools;
use crate::steer::reader;

/// What a host that starts in the folder of `fixture` now would ask Claude.
fn saved(fixture: &HostFixture) -> Vec<Layer> {
    let folder = fixture.dir.to_str().unwrap();
    let env = Environment::from_pairs([("EVY_DATA_DIR", folder)]);
    claude_of(&Settings::resolve(&env).unwrap())
}

fn claude_of(settings: &Settings) -> Vec<Layer> {
    let layers = settings.model().layers();
    let claude = |layer: &Layer| layers.is_claude(*layer);
    Layer::ALL.into_iter().filter(claude).collect()
}

fn choose(host: &Host, layer: Layer, source: Source) {
    host.send(Command::ChooseSource { layer, source });
}

/// The snapshot once `layer` is answered by `source`.
async fn answered(host: &mut Host, layer: Layer, source: Source) -> HostSnapshot {
    host.wait_snap("the source I chose", |s| {
        s.sources.change.is_none() && s.sources.choices[&layer].source == source
    })
    .await
}

/// Why the last choice was not made.
async fn refused(host: &mut Host) -> String {
    let failed = |s: &HostSnapshot| s.sources.change.as_ref()?.failed.clone();
    let snap = host
        .wait_snap("why it is not used", |s| failed(s).is_some())
        .await;
    failed(&snap).unwrap()
}

#[tokio::test]
async fn the_source_i_choose_for_the_permissions_reads_my_next_request() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, _asks) = Script::holding(&[]);
    let read_by = Arc::new(Mutex::new(Vec::new()));
    let seen = read_by.clone();
    let models = ModelScripts(Arc::new(move |settings: &Settings| {
        let (seen, claude) = (seen.clone(), claude_of(settings));
        let intent: IntentScript = Arc::new(move |text| {
            seen.lock().unwrap().push(claude.clone());
            neutral_intent()(text)
        });
        (intent, scripted_pages().0, reader("now").0.unwrap())
    }));
    let opts = Opts {
        hooks: EngineHooks {
            models: Some(models),
            ..EngineHooks::default()
        },
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    assert!(!ids(&host.snap().parts).contains(&PartId::Claude));

    choose(&host, Layer::Permissions, Source::Claude);
    let snap = answered(&mut host, Layer::Permissions, Source::Claude).await;
    assert_eq!(saved(&fixture), [Layer::Permissions]);
    assert!(ids(&snap.parts).contains(&PartId::Claude));
    assert_eq!(fixture.fakes.pi.writes(), 0, "the chat stays as it is");
    host.wait_ready(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    hook.check("write", call("workspace_write")).await;
    assert_eq!(*read_by.lock().unwrap(), [[Layer::Permissions]]);

    let busy = host.snap().sources.no_change;
    assert!(busy.is_some(), "a task runs");
    choose(&host, Layer::Permissions, Source::Local);
    host.stop(&chat).await;
    assert_eq!(saved(&fixture), [Layer::Permissions]);

    choose(&host, Layer::Permissions, Source::Local);
    let snap = answered(&mut host, Layer::Permissions, Source::Local).await;
    assert_eq!(saved(&fixture), []);
    assert!(!ids(&snap.parts).contains(&PartId::Claude));
    host.shutdown().await;
}

#[tokio::test]
async fn the_source_i_choose_for_the_chat_is_named_in_both_profiles() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let (script, _asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, fakes, checked_by(&script)).await;
    let named = |layers: &[&str]| {
        let settings = chosen(layers);
        RuntimeKind::ALL.map(|kind| profiles::binding(kind, settings.model()))
    };
    for (source, layers) in [(Source::Claude, &["CHAT"][..]), (Source::Local, &[])] {
        choose(&host, Layer::Chat, source);
        answered(&mut host, Layer::Chat, source).await;
        let [pi, hermes] = named(layers);
        assert_eq!(
            [fakes.pi.model(), fakes.hermes.model()],
            [pi.clone(), hermes]
        );
        host.wait_snap("Pi on it", |s| {
            s.runtime.state == RuntimeState::Ready && s.runtime.model.as_ref() == Some(&pi)
        })
        .await;
        assert_eq!(host.snap().runtime.other_model, None);
    }
    // Neither agent is given it again when it starts.
    assert_eq!([fakes.pi.writes(), fakes.hermes.writes()], [2, 2]);
    host.shutdown().await;
}

#[tokio::test]
async fn a_source_that_does_not_work_is_not_used() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let (script, mut asks) = Script::holding(&[Of::Claude]);
    let mut host = Host::ready(&fixture.dir, fakes, checked_by(&script)).await;
    let before = [fakes.pi.model(), fakes.hermes.model()];
    choose(&host, Layer::Steering, Source::Claude);
    asks.of(Of::Claude).await.send(Err(signed_out())).unwrap();
    assert_eq!(refused(&mut host).await, signed_out().reason());

    script.hold(&[]);
    fakes.pi.reaches_no_model(Some("sign in first"));
    choose(&host, Layer::Chat, Source::Claude);
    host.wait_snap("the agent's reason", |s| {
        let change = s.sources.change.as_ref();
        change.is_some_and(|c| {
            c.failed.as_deref() == Some("sign in first") && c.step.as_deref() == Some(REACHING)
        })
    })
    .await;

    fakes.pi.reaches_no_model(None);
    fakes.hermes.fail_next_write();
    choose(&host, Layer::Chat, Source::Claude);
    host.wait_snap("the profile's reason", |s| {
        let change = s.sources.change.as_ref();
        let failed = change.and_then(|c| c.failed.as_deref());
        failed.is_some_and(|why| why.contains("Hermes"))
    })
    .await;
    assert_eq!([fakes.pi.model(), fakes.hermes.model()], before);
    assert_eq!(saved(&fixture), []);
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;
}

#[tokio::test]
async fn what_a_variable_sets_only_the_variable_changes() {
    let fixture = HostFixture::new();
    let (script, _asks) = Script::holding(&[]);
    let opts = Opts {
        settings: Some(chosen(&["STEERING"])),
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    choose(&host, Layer::Steering, Source::Local);
    choose(&host, Layer::Permissions, Source::Claude);
    let snap = answered(&mut host, Layer::Permissions, Source::Claude).await;
    let steering = snap.sources.choices[&Layer::Steering];
    assert_eq!(steering.source, Source::Claude);
    assert_eq!(steering.set_by, Some("EVY_STEERING_MODEL"));
    assert_eq!(saved(&fixture), [Layer::Permissions]);
    host.shutdown().await;
}

/// Why my agent did not work was of the source before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_did_not_work_is_tried_on_the_new_source() {
    let computer = Computer::new();
    let mut host = standing_in_with_tools(&computer, 1).await;
    choose(&host, Layer::Chat, Source::Claude);
    let snap = host
        .wait_snap("Pi again", |s| {
            s.standing_in.is_none()
                && s.runtime.kind == RuntimeKind::Pi
                && s.runtime.state == RuntimeState::Ready
        })
        .await;
    let named = profiles::binding(RuntimeKind::Pi, chosen(&["CHAT"]).model());
    assert_eq!(snap.runtime.model, Some(named));
    host.shutdown().await;
}
