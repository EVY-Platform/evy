//! The full check of an agent: its programs, a throwaway session that EVY's hook attaches from, and
//! the model only its profile names.

use evy_contracts::runtime_names::ModelBinding;
use evy_host::deps::fake::FakeFailure;
use evy_host::fresh::new_id;
use evy_host::model::check::ModelTarget;
use evy_host::runtime::fake::FakeOpen;

use super::*;
use crate::turns::another_model;

#[tokio::test]
async fn the_agent_is_ready_when_its_hook_attached_from_the_checks_session() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = fixture.ready().await;
    let snap = host.snap();
    assert_eq!(part(&snap, PI).health, PartHealth::Ready);
    let checked = part(&snap, PI).checked.clone().unwrap();
    assert!(checked.contains(&FX.agent_names.pi), "{checked}");
    waits::until("the session gone", TIMING.timeout(), || {
        pi.discarded().len() == 1
    })
    .await;
    // Nothing was sent in it, and it is no session of a chat.
    assert!(pi.prompted().is_empty());
    assert_eq!(snap.runtime.session_id, None);
    host.prompt(None, &FX.prompts.greeting).await.ok();
    assert_ne!(pi.prompted(), pi.discarded());
    host.shutdown().await;
}

#[tokio::test]
async fn a_started_agent_with_no_attach_is_still_checking() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.skip_check_attach();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host
        .wait_snap("Pi runs", |s| {
            s.runtime.state == RuntimeState::Ready && waited_for(s) == [PI]
        })
        .await;
    assert!(snap.runtime.agent.is_some());
    waits::until("the check's session", TIMING.timeout(), || {
        opened(&fixture).is_some()
    })
    .await;
    assert_eq!(waited_for(&host.snap()), [PI]);
    let attach = |session: String| json!({ "verb": WIRE["attach"]["verb"], "session_id": session });
    // An attach from another session proves nothing. The second answer comes after what the first
    // changed was published.
    for _ in 0..2 {
        assert_eq!(host.ask_hook(&attach(new_id())).await.0, 200);
    }
    assert_eq!(waited_for(&host.snap()), [PI]);
    let own = attach(opened(&fixture).unwrap());
    assert_eq!(host.ask_hook(&own).await.0, 200);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test]
async fn no_turn_starts_before_the_checks_session_attached() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_check().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_snap("only Pi is checked", |s| {
        s.runtime.state == RuntimeState::Ready && waited_for(s) == [PI]
    })
    .await;
    let now = now_ms();
    let due = now + FX.scheduling.scheduled_tool_due_in_ms;
    schedule_for(&host, Frequency::Once, now, due);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    host.refused(None, &FX.prompts.greeting).await;
    assert!(host.snap().active_turn.is_none());
    pi.release_check().unwrap();
    host.wait_event(is_admission).await;
    host.shutdown().await;
}

#[tokio::test]
async fn the_checks_session_is_closed_when_the_agent_can_close_one() {
    for (version, closes) in [(None, true), (Some("0.0.9"), false)] {
        let fixture = HostFixture::new();
        let pi = &fixture.fakes.pi;
        if let Some(version) = version {
            pi.run_version(version);
        }
        let mut host = fixture.ready().await;
        waits::until("the session gone", TIMING.timeout(), || {
            pi.discarded().len() == 1 && opened(&fixture).is_none()
        })
        .await;
        let closed = if closes { pi.discarded() } else { Vec::new() };
        assert_eq!(pi.closed(), closed, "{version:?}");
        host.prompt(None, &FX.prompts.greeting).await.ok();
        host.shutdown().await;
    }
}

#[tokio::test]
async fn an_agent_whose_hook_never_attaches_is_failed() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.skip_check_attach();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    waits::until("the check's session", TIMING.timeout(), || {
        opened(&fixture).is_some()
    })
    .await;
    host.wait_snap("Pi runs", |s| s.runtime.state == RuntimeState::Ready)
        .await;
    host.clock.advance(limit(PI));
    let snap = host
        .wait_snap("Pi failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = &snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("did not connect its permission checks"));
    assert_eq!(broken(&snap), [PI]);
    assert_eq!(part(&snap, PI).health, failed(error));
    assert!(host.observed.hook.current().is_none(), "Pi was stopped");

    pi.attach_check();
    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;

    // As when its open dies because the hook did not load.
    pi.end_check_as(&[FakeOpen::Die]);
    host.send(Command::RestartRuntime);
    let snap = host.wait_broken(&[PI]).await;
    assert_ne!(part(&snap, PI).health, PartHealth::Ready);
    host.shutdown().await;
}

#[tokio::test]
async fn an_agent_that_refuses_the_checks_session_is_failed_and_goes_on_running() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.end_check_as(&[FakeOpen::Refuse]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host.wait_broken(&[PI]).await;
    let PartHealth::Failed { reason } = &part(&snap, PI).health else {
        unreachable!()
    };
    assert!(reason.contains("the session is unknown"), "{reason}");
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    // The next session it opens is as good.
    host.send(Command::CheckPart(PI));
    assert_eq!(host.part_checked().await.health, PartHealth::Ready);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// Its restarts count until a check passes, so they end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_exits_in_each_check_is_not_restarted_for_ever() {
    let backoff = &FX.restart_backoff;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.end_check_as(&vec![FakeOpen::Exit; backoff.attempts + 1]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, backoff.opts(Duration::ZERO));
    host.wait_snap("Pi failed", |s| {
        matches!(&s.runtime.state, RuntimeState::Failed { error } if error.contains("keeps stopping"))
    })
    .await;
    assert_eq!(pi.starts(), backoff.attempts + 1);
    host.shutdown().await;
}

#[tokio::test]
async fn the_agents_own_model_is_checked_once_per_address_model_and_context() {
    let other = another_model(RuntimeKind::Pi);
    let target = |s: &Settings, id: &str| {
        Checked::Model(ModelTarget {
            address: s.model().ollama().base(),
            model: id.to_owned(),
            context: s.model().ollama_context(),
        })
    };
    let settings = Settings::defaults();
    let evys = target(&settings, settings.model().id());
    let elsewhere = ModelBinding {
        address: None,
        ..other.clone()
    };
    for (named, asked) in [
        (None, vec![evys.clone()]),
        (
            Some(other.clone()),
            vec![evys.clone(), target(&settings, &other.model)],
        ),
        // EVY has nowhere to ask it.
        (Some(elsewhere), vec![evys]),
    ] {
        let fixture = HostFixture::new();
        if let Some(model) = named {
            fixture.fakes.pi.name_model(model);
        }
        let (script, _asks) = Script::holding(&[]);
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
        let mut models = script.said.lock().unwrap().checked.clone();
        models.retain(|checked| matches!(checked, Checked::Model(_)));
        models.sort_by_key(of);
        assert_eq!(models, asked);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn the_agents_own_model_failing_fails_the_agent_only() {
    let fixture = HostFixture::new();
    let other = another_model(RuntimeKind::Pi);
    fixture.fakes.pi.name_model(other.clone());
    let (script, mut asks) = Script::holding(&[Of::AgentsModel]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let wrong = CheckFault::from(ModelFault::WrongAnswer);
    let verdict = asks.of(Of::AgentsModel).await;
    host.wait_snap("only Pi is checked", |s| waited_for(s) == [PI])
        .await;
    verdict.send(Err(wrong.clone())).unwrap();
    let snap = host.wait_broken(&[PI]).await;
    let PartHealth::Failed { reason } = &part(&snap, PI).health else {
        unreachable!()
    };
    assert!(
        reason.contains(&other.model) && reason.contains(&wrong.reason()),
        "{reason}"
    );
    assert_eq!(part(&snap, PartId::LocalModel).health, PartHealth::Ready);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_that_was_put_back_does_not_fail_the_part() {
    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    adapter.publish(NEW);
    adapter.fail_updates(Some(FakeFailure::WentBack));
    let mut host = computer.start().await;
    host.first_check();
    let shown = host.failed("pi-acp").await;
    assert!(shown.failure.unwrap().contains("earlier version is back"));
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(part(&snap, PI).health, PartHealth::Ready);
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_agents_failed_gives_both_reasons() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let mut host = fixture.ready().await;
    hermes.fail_next_starts(1);
    pi.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_broken(&[PI, PartId::Hermes]).await;
    let Some(Blocked::Failed { parts }) = &snap.blocked else {
        unreachable!()
    };
    for (part, agent) in parts.iter().zip(["Pi", "Hermes"]) {
        let PartHealth::Failed { reason } = &part.health else {
            panic!("{part:?}")
        };
        assert!(reason.contains(&format!("starting {agent}")), "{reason}");
    }
    let why = host.refused(None, &FX.prompts.greeting).await;
    assert!(why.contains("Pi is not working") && why.contains("Hermes is not working"));

    // Once one works, what was wrong with the other holds nothing back.
    host.send(Command::RestartRuntime);
    host.wait_snap("Pi works", |s| s.blocked.is_none()).await;
    host.shutdown().await;
}
