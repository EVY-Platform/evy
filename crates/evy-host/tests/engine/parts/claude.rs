//! Claude, when I chose it for a layer: which profile names it, and what depends on its check.

use evy_host::config::Environment;
use evy_host::model::claude::ClaudeFault;
use evy_host::runtime::profiles;

use super::*;

pub(super) fn chosen(layers: &[&str]) -> Settings {
    let names = layers.iter().map(|layer| format!("EVY_{layer}_MODEL"));
    Settings::resolve(&Environment::from_pairs(names.map(|name| (name, "claude")))).unwrap()
}

pub(super) fn signed_out() -> CheckFault {
    ClaudeFault::Refused("Not logged in".to_owned()).into()
}

/// An agent's profile is written when it first starts after the choice changed and not at the next
/// start, so that what I set in it myself stays.
#[tokio::test]
async fn the_choice_for_the_chat_reaches_each_agent_once() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let start = async |layers: &[&str], to: RuntimeKind| {
        let opts = Opts {
            settings: Some(chosen(layers)),
            ..Opts::default()
        };
        let mut host = Host::ready(&fixture.dir, fakes, opts).await;
        if to != RuntimeKind::Pi {
            host.send(Command::SwitchRuntime(to));
            host.wait_ready(to).await;
            let needed = ids(&host.snap().parts).contains(&PartId::Claude);
            assert!(!needed, "Hermes reaches Claude by itself");
            host.send(Command::SwitchRuntime(RuntimeKind::Pi));
            host.wait_ready(RuntimeKind::Pi).await;
        }
        let snap = host.snap();
        host.shutdown().await;
        drop(host);
        lock_released(&fixture.dir, "the run released the lock").await;
        snap
    };
    let evys_for = |kind, layers: &[&str]| profiles::binding(kind, chosen(layers).model());
    let evys = |layers: &[&str]| evys_for(RuntimeKind::Pi, layers);
    let mine = evy_contracts::runtime_names::ModelBinding {
        model: "mine".to_owned(),
        ..evys(&[])
    };

    let snap = start(&["CHAT"], RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.model, Some(evys(&["CHAT"])));
    assert_eq!(snap.runtime.other_model, None);
    let needed = ids(&snap.parts).contains(&PartId::Claude);
    assert!(needed, "Pi reaches Claude through Claude Code");
    let claude_in_hermes = evys_for(RuntimeKind::Hermes, &["CHAT"]);
    let named = fakes.hermes.model();
    assert_ne!(named, claude_in_hermes, "Hermes did not start");

    fakes.pi.name_model(mine.clone());
    let snap = start(&["CHAT"], RuntimeKind::Hermes).await;
    assert_eq!(snap.runtime.other_model.unwrap().agents, mine);
    assert_eq!(fakes.hermes.model(), claude_in_hermes);

    let snap = start(&[], RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.model, Some(evys(&[])));
    fakes.pi.name_model(mine.clone());
    let snap = start(&[], RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.other_model.unwrap().agents, mine);
}

#[tokio::test]
async fn a_claude_that_is_signed_out_blocks_the_work_that_needs_it() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Claude]);
    let opts = Opts {
        settings: Some(chosen(&["PERMISSIONS"])),
        ..checked_by(&script)
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let verdict = asks.of(Of::Claude).await;
    verdict.send(Err(signed_out())).unwrap();
    let snap = host.wait_broken(&[PartId::Claude]).await;
    let reason = signed_out().reason();
    assert!(reason.contains("Not logged in"), "{reason}");
    assert_eq!(part(&snap, PartId::Claude).health, failed(reason));
    assert_eq!(part(&snap, PartId::LocalModel).health, PartHealth::Ready);

    host.send(Command::CheckPart(PartId::Claude));
    asks.of(Of::Claude).await.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// The reading went to Claude, so the local model is not at fault.
#[tokio::test]
async fn a_request_claude_could_not_read_has_claude_checked() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, _asks) = Script::holding(&[]);
    let opts = Opts {
        settings: Some(chosen(&["PERMISSIONS"])),
        intent: Arc::new(|_| Box::pin(std::future::ready(None))),
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let ended = host.finish(&chat).await.error;
    let says = unchecked("request_unanswered_by_claude");
    assert_eq!(ended.as_deref(), Some(says));
    waits::until("the check", TIMING.timeout(), || {
        script.checks(Of::Claude) > 1
    })
    .await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_task_waits_for_a_claude_that_is_signed_out_and_goes_on_after_i_sign_in() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, mut asks) = Script::holding(&[]);
    let opts = Opts {
        settings: Some(chosen(&["PERMISSIONS"])),
        intent: Arc::new(|_| Box::pin(std::future::ready(None))),
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    script.hold(&[Of::Claude]);
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let verdict = asks.of(Of::Claude).await;
    verdict.send(Err(signed_out())).unwrap();
    host.wait_broken(&[PartId::Claude]).await;
    let snap = host.paused(&chat).await;
    host.paused_for(&chat, &snap).await;

    script.hold(&[]);
    host.send(Command::CheckPart(PartId::Claude));
    host.goes_on(&chat).await;
    host.stop(&chat).await;
    host.shutdown().await;
}
