//! Runtime switches: draining, rollback, refusals and quitting part way.

use evy_contracts::parts::{PartHealth, REPAIR_TEXT};
use evy_host::api::SwitchStep;
use evy_host::runtime::native_tools;

use super::pausing::breakable;
use super::waiting::message;
use super::*;
use crate::tools::{Computer, NEW};

impl Host {
    /// The snapshot says a switch cannot be asked for because of `why`, and one asked for anyway is
    /// refused with it.
    async fn no_switch(&mut self, why: &str) {
        let snap = self
            .wait_snap(why, |s| s.no_switch.as_deref() == Some(why))
            .await;
        for to in RuntimeKind::ALL {
            self.send(Command::SwitchRuntime(to));
            self.wait_logged(&format!("switch to {to} refused: {why}"))
                .await;
        }
        let now = self.snap();
        assert_eq!(now.selected_runtime, snap.selected_runtime);
        assert_eq!(now.switch, snap.switch, "{why}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_swap_keeps_the_conversation_in_both_directions() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let told = host.prompt(None, &FX.recall.code.plant).await;
    told.ok();
    let conv = told.conversation_id;

    host.switch(RuntimeKind::Hermes).await;
    assert_eq!(
        host.snap().runtime.agent.unwrap().name,
        FX.agent_names.hermes
    );
    assert_eq!(fakes.pi.stops(), 1, "the old runtime was stopped");
    let on_hermes = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(on_hermes.runtime, RuntimeKind::Hermes);
    assert_eq!(on_hermes.ok(), FX.recall.code.answer);
    assert_eq!(fakes.hermes.imports().len(), 1);
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Hermes));

    host.switch(RuntimeKind::Pi).await;
    let back = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(back.runtime, RuntimeKind::Pi);
    assert_eq!(back.ok(), FX.recall.code.answer);
    // Pi's session missed the Hermes turn, so it re-imported both turns.
    let pi_imports = fakes.pi.imports();
    assert_eq!(pi_imports.len(), 1);
    assert_eq!(pi_imports[0].turns.len(), 2);
    let turns = host.store.turns(&conv).unwrap();
    let runtimes: Vec<_> = turns.iter().map(|t| t.runtime).collect();
    assert_eq!(
        runtimes,
        vec![RuntimeKind::Pi, RuntimeKind::Hermes, RuntimeKind::Pi]
    );
    assert_eq!(fakes.pi.starts(), 2);
    assert_eq!(fakes.hermes.stops(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switch_waits_for_the_active_turn_and_messages_wait_while_draining() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let store = host.store.clone();
    let turns_at_stop = Arc::new(Mutex::new(None));
    {
        let turns_at_stop = turns_at_stop.clone();
        fakes.pi.on_stop(move || {
            *turns_at_stop.lock().unwrap() = Some(store.counts().unwrap().turns);
        });
    }

    let conv = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&conv).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    assert_eq!(snap.switch.as_ref().unwrap().step, SwitchStep::Drain);
    assert!(snap.active_turn.is_some());
    let next = message(&new_id(), &FX.prompts.probe);
    let to = RuntimeKind::Hermes;
    assert_eq!(host.held(&next).await, Blocked::Switching { to });

    fakes.pi.release_turns().unwrap();
    let reply = host.finish(&conv).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.long));
    assert_eq!(host.echoes_next(&next).await.runtime, to);
    assert_eq!(
        *turns_at_stop.lock().unwrap(),
        Some(1),
        "committed before Pi stopped"
    );
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].runtime, RuntimeKind::Pi);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_finishing_as_drain_begins_is_committed_before_the_old_runtime_stops() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.pi.set_chunk_delay_ms(FX.chunk_delays.drain_race_ms);
    let mut host = fixture.ready().await;
    let store = host.store.clone();
    let turns_at_stop = Arc::new(Mutex::new(None));
    {
        let turns_at_stop = turns_at_stop.clone();
        fakes.pi.on_stop(move || {
            *turns_at_stop.lock().unwrap() = Some(store.counts().unwrap().turns);
        });
    }

    let gate = fakes.hermes.hold_next_prepare();
    host.send_prompt(None, &FX.prompts.drain_race);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let (conv, _) = host.wait_started().await;
    host.wait_chunk(&conv).await;
    // Drain begins while the reply is finishing.
    gate.notify_one();
    let reply = host.finish(&conv).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.drain_race));
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(*turns_at_stop.lock().unwrap(), Some(1));
    assert_eq!(host.turn_ids(&conv).len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_drain_lets_the_switch_proceed() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;

    let conv = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    host.send(Command::CancelTurn);
    let reply = host.finish(&conv).await;
    assert!(reply.cancelled, "{reply:?}");
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(host.snap().selected_runtime, RuntimeKind::Hermes);
    assert_eq!(host.store.counts().unwrap().turns, 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_to_the_selected_runtime_is_a_no_op() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    host.wait_logged("already selected").await;
    let snap = host.snap();
    assert!(snap.switch.is_none());
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(
        (fakes.pi.prepares(), fakes.pi.starts(), fakes.pi.stops()),
        (1, 1, 0)
    );
    assert_eq!(fakes.hermes.prepares(), 0);
    assert_eq!(fakes.pi.agent_pid(), Some(pid));
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_switch_request_is_refused_while_one_runs() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let gate = fakes.hermes.hold_next_prepare();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("preparing", |s| {
        s.switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::Prepare)
    })
    .await;
    // The current runtime keeps answering while the target prepares.
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    host.wait_logged("switch to Pi refused").await;
    host.wait_logged("switch to Hermes refused").await;
    gate.notify_one();
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(fakes.hermes.prepares(), 1);
    assert_eq!(fakes.hermes.starts(), 1);
    assert_eq!(host.snap().selected_runtime, RuntimeKind::Hermes);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Whichever step of a switch fails, Pi comes back with the error and the chat, the failed switch
/// clears its in-flight state and the next switch succeeds. (The held-rollback quit test checks
/// what is shown while rollback runs.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_switch_rolls_back_and_the_next_one_succeeds() {
    type Fail = fn(&HostFixture);
    // The error, whether the target was started before it, and what fails.
    let faults: [(&str, bool, Fail); 2] = [
        ("stopping Pi: scripted stop failure", false, |f| {
            f.fakes.pi.fail_next_stop();
        }),
        ("scripted start failure", true, |f| {
            f.fakes.hermes.fail_next_starts(1);
        }),
    ];
    for (cause, started, fail) in faults {
        let fixture = HostFixture::new();
        let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
        let mut host = fixture.ready().await;
        let conv = host.plant().await;
        let old_pid = pi.agent_pid().unwrap();

        fail(&fixture);
        host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
        let snap = host.wait_rollback().await;
        let status = snap.switch.unwrap();
        assert_eq!(
            (status.from, status.to, status.step),
            (RuntimeKind::Pi, RuntimeKind::Hermes, SwitchStep::RollBack)
        );
        let error = status.error.unwrap();
        assert!(error.contains(cause), "{cause}: {error}");
        host.wait_logged("switch to Hermes failed").await;
        assert_eq!(snap.selected_runtime, RuntimeKind::Pi, "{cause}");
        assert_ne!(host.saved_runtime(), Some(RuntimeKind::Hermes), "{cause}");
        assert_eq!(hermes.starts(), usize::from(started), "{cause}");
        assert_eq!(hermes.stops(), 1, "{cause}: the target was stopped");
        assert_eq!((pi.stops(), pi.starts()), (1, 2), "{cause}: Pi restarted");
        assert!(!alive(old_pid), "{cause}: the old Pi agent was shut down");
        assert!(alive(pi.agent_pid().unwrap()), "{cause}");
        let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
        assert_eq!(reply.runtime, RuntimeKind::Pi);
        assert_eq!(reply.ok(), FX.recall.code.answer);

        host.switch(RuntimeKind::Hermes).await;
        assert_eq!(pi.stops(), 2, "{cause}: the restarted Pi was stopped");
        assert_eq!(host.saved_runtime(), Some(RuntimeKind::Hermes), "{cause}");
        let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
        assert_eq!(reply.runtime, RuntimeKind::Hermes);
        assert_eq!(reply.ok(), FX.recall.code.answer);
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// The target runs by then: it is stopped, and the saved agent is the one from before the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_that_cannot_be_saved_stops_evy() {
    let fixture = HostFixture::new();
    let hermes = &fixture.fakes.hermes;
    let mut host = fixture.ready().await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let fault = WriteFault::on_selected_runtime(&db, &[Write::Insert]);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.contains("saving the selection"), "{failure}");
    assert_eq!(hermes.starts(), 1);
    let target = hermes.agent_pid().unwrap();
    assert_exits(target, TIMING.timeout(), "the stop").await;
    assert_eq!(host.snap().selected_runtime, RuntimeKind::Pi);
    drop((fault, host));

    let mut host = fixture.ready().await;
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Pi));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_stop_and_a_failed_rollback_start_leaves_the_runtime_failed() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host.plant().await;

    fakes.pi.fail_next_stop();
    fakes.pi.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("rollback failed", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
                && s.runtime.kind == RuntimeKind::Pi
                && matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("starting Pi"), "{error}");
    assert!(error.contains("scripted start failure"), "{error}");
    assert!(snap.runtime.agent.is_none());
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!(fakes.hermes.starts(), 0, "the target was never started");
    assert_eq!(fakes.pi.starts(), 2, "the rollback start was attempted");
    host.wait_logged("going back failed too").await;

    let next = message(&conv, &FX.recall.code.ask);
    let blocked = host.held(&next).await;
    assert!(
        matches!(&blocked, Blocked::Failed { parts }
        if parts.iter().any(|part| part.id == PartId::Pi
            && matches!(&part.health, PartHealth::Failed { reason }
                if reason.contains("scripted start failure")))),
        "{blocked:?}"
    );

    waits::never("a failed rollback is retried", || {
        (fakes.pi.starts(), fakes.hermes.starts()) != (2, 0)
    })
    .await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// Otherwise commands would run whose leftovers no stop could find.
#[tokio::test]
async fn a_launch_that_cannot_prepare_commands_fails_the_start() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let place = native_tools::command_marks(&DataLayout::new(&fixture.dir), RuntimeKind::Pi);
    let blocked = Path::new(&pi.describe().session_cwd).join(place.path.file_name().unwrap());
    std::fs::create_dir_all(&blocked).unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host
        .wait_snap("the start failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("starting Pi"), "{error}");
    assert!(error.contains(blocked.to_str().unwrap()), "{error}");
    host.wait_logged(&error).await;
    assert_eq!(pi.agent_pid(), None, "nothing was started");

    std::fs::remove_dir(&blocked).unwrap();
    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_target_prepare_changes_nothing() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    fakes.hermes.fail_next_prepare();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("switch failed", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
        })
        .await;
    assert_eq!(snap.switch.unwrap().step, SwitchStep::Prepare);
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!((fakes.pi.starts(), fakes.pi.stops()), (1, 0));
    assert_eq!(fakes.hermes.starts(), 0);
    assert_eq!(fakes.pi.agent_pid(), Some(pid));
    assert!(alive(pid));
    assert_eq!(
        host.prompt(None, &FX.prompts.greeting).await.runtime,
        RuntimeKind::Pi
    );

    host.switch(RuntimeKind::Hermes).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// Rollback could not stop the target that had started, so it may still run: quitting stops it
/// too, after the current runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_after_a_rollback_whose_stop_failed_stops_both_runtimes() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let stops = Arc::new(Mutex::new(Vec::new()));
    for (fake, kind) in [
        (&fakes.pi, RuntimeKind::Pi),
        (&fakes.hermes, RuntimeKind::Hermes),
    ] {
        let stops = stops.clone();
        fake.on_stop(move || stops.lock().unwrap().push(kind));
    }
    fakes.hermes.fail_next_starts(1);
    fakes.hermes.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let error = host.wait_rollback().await.switch.unwrap().error.unwrap();
    assert!(!error.contains("stopping Hermes"), "{error}");
    host.wait_logged("stopping Hermes: scripted stop failure")
        .await;
    assert_eq!(fakes.hermes.starts(), 1, "the target had started");
    assert_eq!(
        *stops.lock().unwrap(),
        [RuntimeKind::Pi, RuntimeKind::Hermes]
    );

    host.shutdown().await;
    assert_eq!(
        *stops.lock().unwrap(),
        [
            RuntimeKind::Pi,
            RuntimeKind::Hermes,
            RuntimeKind::Pi,
            RuntimeKind::Hermes
        ],
        "quitting stops Pi, then Hermes"
    );
}

/// Quit while rollback is stuck stopping the target: both runtimes are still stopped, and the
/// engine does not wait for that stop to finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_during_a_rollback_stops_both_runtimes() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let old_pid = fakes.pi.agent_pid().unwrap();

    let _held = fakes.hermes.hold_next_stop();
    fakes.pi.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("rolling back", |s| {
        s.switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::RollBack && w.error.is_none())
    })
    .await;
    waits::until(
        "the rollback to stop Hermes",
        TIMING.short_timeout(),
        || fakes.hermes.stops() > 0,
    )
    .await;
    assert!(
        host.snap()
            .switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::RollBack && w.error.is_none()),
        "rollback shows no error while it stops Hermes, and quit arrives before it does"
    );

    host.shutdown().await;
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    assert_eq!(
        fakes.pi.starts(),
        1,
        "rollback was aborted before Pi restarted"
    );
    assert_eq!(fakes.hermes.starts(), 0);
    assert_eq!(fakes.pi.stops(), 2, "the failed switch plus quit");
    assert_eq!(fakes.hermes.stops(), 2, "the held rollback stop plus quit");
    assert!(!alive(old_pid));
    lock_released(&fixture.dir, "lock released").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_still_finishes_when_stopping_the_second_runtime_fails() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    fakes.hermes.fail_next_stop();
    host.shutdown().await;
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    assert!(host.seen.iter().any(|e| matches!(
        e,
        Event::Log(l) if l.message.contains("stopping Hermes") && l.message.contains("scripted stop failure")
    )));
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.hermes.stops(), 1);
    assert!(!alive(pid));
    lock_released(&fixture.dir, "lock released").await;
}

/// A failed switch goes back to the runtime EVY opened with, which still refuses its settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rollback_never_starts_a_runtime_that_refused_its_settings() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.hermes.refuse_settings();
    fakes.pi.fail_next_starts(1);
    let opts = Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, fakes, opts);
    host.wait_snap("the start failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;

    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    let snap = host
        .wait_snap("the rollback ended", |s| {
            s.switch.as_ref().is_some_and(|s| s.error.is_some())
        })
        .await;
    assert_eq!(fakes.pi.starts(), 1, "the switch got past the stop");
    assert_eq!(snap.selected_runtime, RuntimeKind::Hermes);
    let RuntimeState::Failed { error } = &snap.runtime.state else {
        panic!("{:?}", snap.runtime.state);
    };
    assert!(error.contains("settings refusal"), "{error}");
    assert_eq!(fakes.hermes.starts(), 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_to_a_runtime_that_refuses_its_settings_changes_nothing() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.hermes.refuse_settings();
    let mut host = fixture.ready().await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("the switch failed", |s| {
            s.switch.as_ref().is_some_and(|s| s.error.is_some())
        })
        .await;
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!((fakes.pi.starts(), fakes.pi.stops()), (1, 0));
    assert_eq!((fakes.hermes.prepares(), fakes.hermes.starts()), (0, 0));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_snapshot_says_why_no_switch_can_be_asked_for() {
    let texts = &REPAIR_TEXT.no_switch;
    let agent = |text, kind: RuntimeKind| fill(text, &[("agent", kind.display_name())]);
    let (to, from) = (RuntimeKind::Hermes, RuntimeKind::Pi);

    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    pi.hold_check().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.no_switch(&texts.getting_ready).await;
    pi.release_check().unwrap();
    assert_eq!(host.wait_ready(from).await.no_switch, None);

    let prepared = hermes.hold_next_prepare();
    let going_back = hermes.hold_next_stop();
    hermes.fail_next_starts(1);
    host.send(Command::SwitchRuntime(to));
    host.no_switch(&agent(&texts.switching, to)).await;
    assert_eq!(host.snap().blocked, None, "my messages still go out");
    prepared.notify_one();
    host.no_switch(&agent(&texts.switching_back, from)).await;
    going_back.notify_one();
    assert_eq!(host.wait_rollback().await.no_switch, None);
    host.shutdown().await;
    assert_eq!(host.snap().no_switch.as_ref(), Some(&texts.closing));

    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    adapter.publish(NEW);
    let updated = adapter.hold_updates();
    let mut host = computer.start().await;
    host.first_check();
    let updating = fill(&texts.updating, &[("tool", "Pi's ACP adapter")]);
    host.no_switch(&updating).await;
    updated.notify_one();
    host.wait_ready(from).await;
    host.shutdown().await;
}

/// The switch is the way off an agent that does not work, so only the task is in its way.
#[tokio::test]
async fn a_paused_task_is_in_the_way_of_a_switch_and_a_failed_part_is_not() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    model.breaks();
    host.paused(&chat).await;
    host.no_switch(&REPAIR_TEXT.no_switch.paused).await;
    assert!(host.stop(&chat).await.cancelled);
    let snap = host
        .wait_snap("a switch can be asked for", |s| s.no_switch.is_none())
        .await;
    assert!(matches!(snap.blocked, Some(Blocked::Failed { .. })));
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("on Hermes", |s| s.selected_runtime == RuntimeKind::Hermes)
        .await;
    host.shutdown().await;
}
