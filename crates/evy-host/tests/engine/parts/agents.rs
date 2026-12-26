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
    let schedule = schedule_for(&host, Frequency::Once, now, due);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    host.leaves_its_run_waiting(&schedule).await;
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

/// The check has one limit: a session that opens late leaves its hook only the rest of it.
#[tokio::test]
async fn a_hook_has_what_the_open_left_of_the_checks_time() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_check().unwrap();
    pi.skip_check_attach();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_snap("only Pi is checked", |s| {
        s.runtime.state == RuntimeState::Ready && waited_for(s) == [PI]
    })
    .await;
    let rest = Settings::defaults().engine().approvals.attach_wait / 2;
    host.clock.advance(limit(PI).checked_sub(rest).unwrap());
    pi.release_check().unwrap();
    waits::until("the check's session", TIMING.timeout(), || {
        opened(&fixture).is_some()
    })
    .await;
    // The engine has the agent's answer by the time it answers these.
    let other = json!({ "verb": WIRE["attach"]["verb"], "session_id": new_id() });
    for _ in 0..2 {
        assert_eq!(host.ask_hook(&other).await.0, 200);
    }
    host.clock.advance(rest);
    // The engine's clock also runs by itself, so a limit of the hook's own would end soon after.
    timeout(rest / 2, host.wait_broken(&[PI]))
        .await
        .expect("the hook got more than the rest of the time");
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

#[tokio::test]
async fn an_agent_whose_program_is_gone_is_failed_and_opens_no_session() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Agent]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let gone = CheckFault::Gone(fixture.dir.join("pi"));
    asks.of(Of::Agent).await.send(Err(gone.clone())).unwrap();
    let snap = host.wait_broken(&[PI]).await;
    assert_eq!(part(&snap, PI).health, failed(gone.reason()));
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(opened(&fixture), None);
    // A look that finds it again is a reason to check.
    host.look();
    asks.of(Of::Agent).await.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(fixture.fakes.pi.discarded().len(), 1);
    host.shutdown().await;
}

/// Its session is an open like a task's: neither starts while the other is under way.
#[tokio::test]
async fn an_agent_is_checked_again_between_tasks_and_none_starts_meanwhile() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let (chat, _hook) = host.streaming(&FX.prompts.greeting).await;
    pi.hold_sessions().unwrap();
    host.send(Command::CheckPart(PI));
    // The loop took that first, and showed what came of it before it answered the second of these.
    for _ in 0..2 {
        host.send(Command::CheckPart(PartId::Settings));
        assert_eq!(host.part_checked().await.id, PartId::Settings);
    }
    assert_eq!(host.snap().blocked, None, "no session opens during a task");
    host.stop(&chat).await;
    host.wait_snap("Pi is checked", |s| waited_for(s) == [PI])
        .await;
    let why = host.refused(None, &FX.prompts.greeting).await;
    assert!(why.contains("getting ready"), "{why}");
    pi.release_sessions().unwrap();
    let status = host.part_checked().await;
    assert_eq!((status.id, status.health), (PI, PartHealth::Ready));
    host.shutdown().await;
}

/// Its restarts are counted from the last check it passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_passed_its_check_may_stop_as_often_again() {
    let backoff = &FX.restart_backoff;
    let fixture = HostFixture::new();
    let opts = backoff.opts(Duration::ZERO);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    for restarts in 1..=backoff.attempts + 1 {
        host.prompt(None, &FAKE.keywords.crash).await;
        host.wait_snap("restarted", |s| {
            s.blocked.is_none() && s.runtime.restart_count as usize == restarts
        })
        .await;
    }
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
    let (script, mut asks) = Script::holding(&[Of::Server, Of::Model, Of::AgentsModel]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let wrong = CheckFault::from(ModelFault::WrongAnswer);
    // It is on the server EVY manages, so it waits for that one as EVY's own model does.
    let server = asks.of(Of::Server).await;
    host.wait_snap("Pi waits for the server", |s| {
        let pi = s.parts.iter().find(|part| part.id == PI);
        pi.is_some_and(|pi| pi.waits_for == Some(PartId::Ollama))
    })
    .await;
    server.send(Ok(())).unwrap();
    // A model answers one question at a time: the second is asked once the first has answered.
    let evys = asks.of(Of::Model).await;
    host.send(Command::CheckPart(PartId::Settings));
    host.part_checked().await;
    assert_eq!(script.checks(Of::AgentsModel), 0);
    evys.send(Ok(())).unwrap();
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

/// What the last look at a tool found counts for the part the tool belongs to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_that_cannot_be_looked_at_fails_its_part() {
    let why = "its folder cannot be read";
    for (tool, id) in [("ollama", PartId::Ollama), ("pi-acp", PI)] {
        let computer = Computer::new();
        let mut host = computer.start().await;
        computer.tool(tool).fail_looks(Some(why));
        host.send(Command::CheckTools);
        let snap = host.wait_broken(&[id]).await;
        assert_eq!(part(&snap, id).health, failed(why), "{tool}");
        computer.tool(tool).fail_looks(None);
        host.send(Command::CheckTools);
        host.wait_ready(RuntimeKind::Pi).await;
        host.shutdown().await;
    }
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
