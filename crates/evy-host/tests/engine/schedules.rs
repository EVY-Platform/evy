//! Schedules: election, missed runs, restarts and the schedule tools.

use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::record::RecordBody;
use evy_contracts::schedule::{Occurrence, Run, RunEvent, RunState, ScheduleStatus};
use evy_host::api::{PeerStatus, ScheduleRank};
use evy_host::host_rank::Connectivity;

use super::*;

#[path = "schedules/blocked.rs"]
mod blocked;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schedule_replicates_and_the_elected_peer_runs_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    let rank_a = HostRank {
        plugged_in: true,
        enough_memory: true,
        connectivity: Connectivity::Ethernet,
        ..HostRank::default()
    };
    let rank_b = HostRank {
        connectivity: Connectivity::Wifi,
        ..rank_a
    };
    let (mut a, mut b, _, _, dir_a, dir_b) =
        synced_pair(tmp.path(), Some(rank_a), Some(rank_b)).await;
    assert!(a.snap().host_id > b.snap().host_id);
    let now = now_ms();
    let schedule = schedule_for(
        &b,
        Frequency::Once,
        now,
        now + FX.scheduling.replicated_due_in_ms,
    );
    wait_until("schedule synced to A", || {
        a.store.schedule(&schedule.id).unwrap().is_some()
    })
    .await;
    wait_until("both hosts have the scheduled reply", || {
        let a_turns = a.store.turns(&schedule.conversation_id).unwrap();
        a_turns.len() == 1 && a_turns == b.store.turns(&schedule.conversation_id).unwrap()
    })
    .await;
    let row = &a.store.turn_rows(&schedule.conversation_id).unwrap()[0];
    assert_eq!(row.origin, a.snap().host_id);
    assert_eq!(row.turn.runtime, RuntimeKind::Pi);
    assert_eq!(row.turn.user_text, FX.schedule.prompt);
    let occurrence = row.turn.scheduled.as_ref().unwrap();
    assert_eq!(occurrence.schedule_id, schedule.id);
    let attempts: Vec<_> = a.store.cursors().unwrap().keys().flat_map(|origin| {
        a.store.records_after(origin, 0, FX.scheduling.run_page).unwrap()
    }).filter(|record| {
        matches!(record.decode().unwrap(), RecordBody::Run(event) if event.run.state == RunState::Started)
    }).collect();
    assert_eq!(attempts.len(), 1);
    for (host, rank, position) in [(&mut a, rank_a, 1), (&mut b, rank_b, 2)] {
        let snapshot = host
            .wait_snap("both hosts ranked", |s| {
                s.schedule_rank
                    == ScheduleRank::Ranked {
                        position,
                        eligible: 2,
                    }
            })
            .await;
        assert_eq!(snapshot.host_rank.unwrap().rank, rank);
    }
    a.shutdown().await;
    b.shutdown().await;
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schedule_read_that_fails_stops_evy() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let now = now_ms();
    schedule_for(
        &host,
        Frequency::Once,
        now,
        now + FX.history.scheduled_due_in_ms,
    );
    let path = store_file(&fixture, StartPart::ChatStore);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE schedules SET body = '{}'")
        .unwrap();
    host.pass_ms(FX.history.scheduled_due_in_ms);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.starts_with("checking schedules"), "{failure}");
}

/// The prompt is never sent: another start could not tell that it had been.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_that_cannot_be_saved_stops_evy() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let now = now_ms();
    let due_in = FX.history.scheduled_due_in_ms;
    schedule_for(&host, Frequency::Once, now, now + due_in);
    let db = store_file(&fixture, StartPart::ChatStore);
    let _fault = WriteFault::on(&db, "schedule_runs", &[Write::Insert]);
    host.pass_ms(due_in);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    assert!(fixture.fakes.pi.prompted().is_empty());
}

/// Gives the saved `schedule` a time zone this EVY does not know, as one that another version saved
/// can have.
fn lose_time_zone(fixture: &HostFixture, schedule: &Schedule) {
    let db = rusqlite::Connection::open(store_file(fixture, StartPart::ChatStore)).unwrap();
    let changed = db.execute(
        "UPDATE schedules SET body = json_set(body, '$.recurrence.timezone', 'Nowhere/Else')
         WHERE id = ?1",
        [&schedule.id],
    );
    assert_eq!(changed.unwrap(), 1);
}

/// The chat store is not at fault: the schedule is reported once and the others run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schedule_whose_next_time_cannot_be_computed_is_reported_and_the_others_run() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let now = now_ms();
    let due_in = FX.history.scheduled_due_in_ms;
    let lost = schedule_for(&host, Frequency::Hourly, now, now + due_in);
    lose_time_zone(&fixture, &lost);
    for _ in 0..2 {
        let now = now_ms();
        let other = schedule_for(&host, Frequency::Once, now, now + due_in);
        host.pass_ms(due_in);
        wait_until("the other schedule ran", || {
            host.turn_ids(&other.conversation_id).len() == 1
        })
        .await;
    }
    host.shutdown().await;
    assert_eq!(host.observed.failure().await, None);
    let reported = format!("schedule {} cannot run: unknown IANA time zone", lost.id);
    let said = |e: &&Event| matches!(e, Event::Log(line) if line.message == reported);
    assert_eq!(host.seen.iter().filter(said).count(), 1);
    assert!(host.turn_ids(&lost.conversation_id).is_empty());
}

/// The same while its run is being prepared, and when I stop that run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_whose_schedule_can_no_longer_be_computed_fails_alone() {
    for (stopped, said) in [
        (false, "EVY could not begin this run: "),
        (true, "recording a run for "),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        fixture.fakes.pi.hold_sessions().unwrap();
        let now = now_ms();
        let due_in = FX.history.scheduled_due_in_ms;
        let lost = schedule_for(&host, Frequency::Once, now, now + due_in);
        host.pass_ms(due_in);
        host.wait_snap("the scheduled turn", |s| s.active_turn.is_some())
            .await;
        lose_time_zone(&fixture, &lost);
        if stopped {
            host.send(Command::CancelTurn);
            host.wait_logged("cancelling the turn").await;
        }
        fixture.fakes.pi.release_sessions().unwrap();
        host.wait_logged(said).await;
        host.plant().await;
        host.shutdown().await;
        assert_eq!(host.observed.failure().await, None);
        assert_eq!(fixture.fakes.pi.prompted().len(), 1, "only my own message");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_about_a_schedule_that_cannot_be_computed_is_reported() {
    let hour = Duration::from_millis(u64::try_from(FX.scheduling.missed.hour_ms).unwrap());
    let fixture = HostFixture::new();
    // The question stays: no other look at the schedules takes it back.
    let opts = Opts::tuned(|o| {
        o.timing.scheduler.offline_gap = hour;
        o.timing.scheduler.tick = hour;
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let first = now_ms() - FX.scheduling.missed.extra_ms;
    let lost = schedule_for(&host, Frequency::Once, first, first);
    host.clock.advance(hour);
    let question = asked(&mut host).await;
    lose_time_zone(&fixture, &lost);
    host.send(answer(&question, "run"));
    host.wait_logged("recording a missed-run decision: unknown IANA time zone")
        .await;
    assert_eq!(
        host.snap().messages,
        [question],
        "it is still to be answered"
    );
    host.shutdown().await;
    assert_eq!(host.observed.failure().await, None);
}

/// The question about missed runs, once EVY asks one.
pub(super) async fn asked(host: &mut Host) -> EvyMessage {
    let snap = host.wait_snap("a missed-run question", |s| s.messages.len() == 1);
    let question = snap.await.messages.remove(0);
    assert_eq!(question.kind, MessageKind::MissedRun);
    question
}

/// The press of the button `choice` of `message`, as it is drawn there.
pub(super) fn answer(message: &EvyMessage, choice: &str) -> Command {
    Command::AnswerMessage {
        message: message.id.clone(),
        revision: message.revision,
        choice: choice.to_owned(),
    }
}

/// An hourly schedule with `missed` runs that came due before now.
pub(super) fn hourly_missed(host: &Host, missed: i64) -> Schedule {
    let times = &FX.scheduling.missed;
    let first = now_ms() - (missed - 1) * times.hour_ms - times.extra_ms;
    schedule_for(host, Frequency::Hourly, first, first)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missed_run_question_is_closed_when_its_runs_are_gone() {
    for paused in [true, false] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        let schedule = hourly_missed(&host, 1);
        let question = asked(&mut host).await;
        // Another computer paused the schedule, or answered the same question.
        let (kind, body) = if paused {
            let paused = Schedule {
                version: new_id(),
                revision: schedule.revision + 1,
                status: ScheduleStatus::Paused,
                ..schedule.clone()
            };
            (RecordKind::Schedule, RecordBody::Schedule(paused))
        } else {
            let run = Run {
                occurrence: Occurrence::due(&schedule.id, schedule.effective_ms),
                version: schedule.version.clone(),
                state: RunState::Skipped,
                at_ms: now_ms(),
                host: "other".to_owned(),
            };
            let run = RunEvent { id: new_id(), run };
            (RecordKind::Run, RecordBody::Run(run))
        };
        (host.store)
            .append_local("other", kind, body.id(), body.to_value())
            .unwrap();
        host.wait_snap("the question is closed", |s| s.messages.is_empty())
            .await;
        let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
        let closed = EvyMessage {
            open: false,
            ..question
        };
        assert_eq!(kept, [closed]);
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_drawn_for_three_missed_runs_does_not_settle_four() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let schedule = hourly_missed(&host, 3);
    let three = asked(&mut host).await;
    assert!(three.text.starts_with("3 scheduled runs"), "{}", three.text);
    host.pass_ms(FX.scheduling.missed.hour_ms);
    let four = host
        .wait_snap("four missed runs", |s| {
            s.messages[0].text.starts_with("4 scheduled runs")
        })
        .await
        .messages
        .remove(0);
    host.replaced(&three, &four).await;
    host.send(answer(&three, "run"));
    host.wait_logged("came too late: run").await;
    assert_eq!(host.store.runs().unwrap(), []);
    assert_eq!(host.snap().messages, std::slice::from_ref(&four));

    host.send(answer(&four, "skip"));
    host.wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|run| run.state == RunState::Skipped));
    host.shutdown().await;
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
}

impl Host {
    /// `new` was asked instead of `old`, which stays in the chat, closed.
    async fn replaced(&self, old: &EvyMessage, new: &EvyMessage) {
        assert_ne!(new.id, old.id);
        assert_eq!((&new.subject, new.revision), (&old.subject, 1));
        let closed = EvyMessage {
            open: false,
            ..old.clone()
        };
        let kept = self.open(&old.conversation_id).await.messages;
        assert!(kept.ends_with(&[closed, new.clone()]), "{kept:?}");
    }
}

/// A computer on my list, as the status of the sync has it.
fn listed(name: &str, state: PeerState) -> PeerStatus {
    PeerStatus {
        name: Some(name.to_owned()),
        state,
        ..PeerStatus::new(name)
    }
}

/// The status on the screen still has it as connected when EVY asks who can run schedules.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_computer_that_just_left_is_named_in_the_question() {
    let (_status, read) = watch::channel(vec![listed("Desk", PeerState::Connected)]);
    let opts = Opts {
        hooks: EngineHooks {
            sync_status: Some(read),
            ..EngineHooks::default()
        },
        ..Opts::tuned(|o| {
            o.timing.scheduler.peer_startup_grace =
                Duration::from_millis(FX.scheduling.missed.peer_grace_ms);
        })
    };
    let fixture = HostFixture::new();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let schedule = hourly_missed(&host, 1);
    let question = asked(&mut host).await;
    assert!(question.text.contains("reach Desk to"), "{}", question.text);
    assert_eq!(host.snap().peers[0].state, PeerState::Connected);
    host.shutdown().await;
    // Nothing else was said before it.
    let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
}

/// Also before the next look at the schedules, when it is my answer that finds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_to_a_replaced_question_does_nothing() {
    let hour = Duration::from_millis(u64::try_from(FX.scheduling.missed.hour_ms).unwrap());
    let absent = |name| listed(name, PeerState::Disconnected);
    let (status, read) = watch::channel(vec![absent("Attic")]);
    let opts = Opts {
        hooks: EngineHooks {
            sync_status: Some(read),
            ..EngineHooks::default()
        },
        // The schedules are looked at when the test moves the clock.
        ..Opts::tuned(|o| {
            o.timing.scheduler.offline_gap = 3 * hour;
            o.timing.scheduler.tick = hour;
            o.timing.scheduler.peer_startup_grace =
                Duration::from_millis(FX.scheduling.missed.peer_grace_ms);
        })
    };
    let fixture = HostFixture::new();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let first = now_ms() - FX.scheduling.missed.extra_ms;
    let schedule = schedule_for(&host, Frequency::Once, first, first);
    host.clock.advance(hour);
    let one = asked(&mut host).await;
    assert!(one.text.contains("reach Attic to"), "{}", one.text);

    status.send_replace(vec![absent("Attic"), absent("Desk")]);
    host.wait_snap("both are listed", |s| s.peers.len() == 2)
        .await;
    host.clock.advance(hour);
    let both = host.wait_snap("both are named", |s| {
        s.messages[0].text.contains("reach Attic, Desk to")
    });
    let both = both.await.messages.remove(0);
    host.replaced(&one, &both).await;
    host.send(answer(&one, "run"));
    host.wait_logged("came too late: run").await;
    assert_eq!(host.snap().messages, std::slice::from_ref(&both));

    status.send_replace(Vec::new());
    host.wait_snap("none is listed", |s| s.peers.is_empty())
        .await;
    host.send(answer(&both, "run"));
    let none = host.wait_snap("none is named", |s| {
        s.messages.iter().any(|message| message.id != both.id)
    });
    let none = none.await.messages.remove(0);
    assert!(!none.text.contains("reach"), "{}", none.text);
    host.replaced(&both, &none).await;

    // What the first one said is true again, so it is that one I am asked.
    status.send_replace(vec![absent("Attic")]);
    host.wait_snap("one is listed", |s| s.peers.len() == 1)
        .await;
    host.send(answer(&none, "run"));
    let again = host.wait_snap("the first question", |s| {
        s.messages.iter().any(|message| message.id != none.id)
    });
    assert_eq!(again.await.messages, std::slice::from_ref(&one));
    let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
    assert_eq!(kept.len(), 3, "{kept:?}");
    assert_eq!(host.store.runs().unwrap(), [], "I was not asked this");
    host.send(answer(&one, "skip"));
    host.wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    host.shutdown().await;
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_does_not_ask_about_the_same_missed_run_twice() {
    let fixture = HostFixture::new();
    let (_status, read) = watch::channel(vec![PeerStatus::new("absent")]);
    let opts = || Opts {
        hooks: EngineHooks {
            sync_status: Some(read.clone()),
            ..EngineHooks::default()
        },
        ..Opts::tuned(|o| {
            o.timing.scheduler.peer_startup_grace = FX.scheduling.peer_grace.grace;
        })
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts()).await;
    let schedule = hourly_missed(&host, 1);
    let question = asked(&mut host).await;
    host.shutdown().await;
    drop(host);

    // It takes the question back while it checks its parts and waits for the other computer, and then
    // asks it in the same place.
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts()).await;
    for open in [false, true] {
        let said = host.wait_event(
            |e| matches!(e, Event::MessageChanged(said) if said.open == open && said.id == question.id),
        );
        said.await;
    }
    assert_eq!(asked(&mut host).await.created_at_ms, question.created_at_ms);
    let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    host.shutdown().await;
}

/// The question I answered stays where it was, closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_missed_after_my_answer_is_asked_about_in_a_new_message() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let schedule = hourly_missed(&host, 1);
    let first = asked(&mut host).await;
    host.send(answer(&first, "skip"));
    host.wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    host.pass_ms(FX.scheduling.missed.hour_ms);
    let second = asked(&mut host).await;
    assert_eq!(second.subject, first.subject, "the same schedule");
    assert_ne!(second.id, first.id);
    assert!(second.created_at_ms > first.created_at_ms);
    let answered = EvyMessage {
        open: false,
        ..first
    };
    let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
    assert_eq!(kept, [answered, second]);
    host.shutdown().await;
}

/// A host with a peer waits up to the peer startup grace for the peer's first offer. When the
/// peer never connects, the host runs a due schedule itself once the grace is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_with_an_absent_peer_runs_schedules_after_the_peer_grace() {
    let g = &FX.scheduling.peer_grace;
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let peer = key_id(&tmp.path().join(&FX.layout.peers[0]));
    let settings = settings::unhurried(|o| o.timing.scheduler.peer_startup_grace = g.grace);
    // Taken before the engine (and its scheduler) starts.
    let opened = now_ms();
    let mut host = Host::ready(
        &tmp.path().join(&FX.layout.host),
        &fakes,
        Opts {
            peers: vec![peer],
            settings: Some(settings),
            ..Opts::synced(&FX.hosts.a)
        },
    )
    .await;
    host.wait_snap("the peer is listed", |s| s.peers.len() == 1)
        .await;
    let now = now_ms();
    let schedule = schedule_for(&host, Frequency::Once, now, now + g.due_in_ms);
    wait_until("the schedule ran", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    assert!(
        host.snap()
            .peers
            .iter()
            .all(|p| p.state != PeerState::Connected)
    );
    let origin = host.snap().host_id;
    let started: Vec<i64> = host
        .store
        .records_after(&origin, 0, FX.scheduling.run_page)
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.decode().unwrap() {
            RecordBody::Run(event)
                if event.run.state == RunState::Started
                    && event.run.occurrence.schedule_id == schedule.id =>
            {
                Some(event.run.at_ms)
            }
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    let waited = started[0] - opened;
    let grace = i64::try_from(g.grace.as_millis()).unwrap();
    let late_by = i64::try_from(g.late_by.as_millis()).unwrap();
    assert!(waited >= grace, "ran {waited} ms after opening");
    assert!(waited < grace + late_by, "ran {waited} ms after opening");
    host.shutdown().await;
    assert_intact(&tmp.path().join(&FX.layout.host));
}

#[tokio::test]
async fn one_answer_settles_every_missed_run_with_one_catch_up() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let missed = &FX.scheduling.missed;
    let first = now_ms() - missed.hours * missed.hour_ms - missed.extra_ms;
    let schedule = schedule_for(&host, Frequency::Hourly, first, first);
    // `hours + 1` hours were missed, more than are listed: the question does not count them, and
    // nothing runs unasked.
    let question = asked(&mut host).await;
    assert_eq!(question.conversation_id, schedule.conversation_id);
    assert!(question.text.starts_with("Many "), "{}", question.text);
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
    // The switch takes it back while it goes on, and it is then the same question.
    host.switch(RuntimeKind::Hermes).await;
    assert_eq!(asked(&mut host).await, question);
    host.send(answer(&question, "run"));
    host.send(answer(&question, "run"));
    wait_until("the catch-up run completed", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    // The scheduled start is announced only after the session import on Hermes, and it carries
    // the id the run is saved and finished under.
    let finished = host
        .wait_event(|e| is_turn_end(e, &schedule.conversation_id))
        .await;
    let started = host.seen.iter().find_map(|e| match e {
        Event::TurnStarted {
            conversation_id,
            turn_id,
            scheduled: true,
            ..
        } if *conversation_id == schedule.conversation_id => Some(turn_id.clone()),
        _ => None,
    });
    let Event::TurnFinished { turn_id, .. } = finished else {
        panic!("the catch-up run failed: {finished:?}");
    };
    assert_eq!(started.as_ref(), Some(&turn_id));
    host.wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    host.shutdown().await;
    // One reply, for the latest missed hour and not the last one listed. The rest are skipped.
    let rows = host.store.turn_rows(&schedule.conversation_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turn.id, turn_id);
    assert_eq!(rows[0].turn.runtime, RuntimeKind::Hermes);
    let ran = rows[0].turn.scheduled.as_ref().unwrap();
    assert_eq!(ran.due_ms, first + missed.hours * missed.hour_ms);
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len() as i64, missed.hours + 1);
    let skipped = runs.iter().filter(|run| run.state == RunState::Skipped);
    assert_eq!(skipped.count() as i64, missed.hours);
    let latest = host.store.run(ran).unwrap().unwrap();
    assert!(matches!(latest.state, RunState::Completed { .. }));
    fixture.assert_intact();
}

#[tokio::test]
async fn restart_marks_dispatched_occurrence_interrupted_without_replaying_it() {
    let fixture = HostFixture::new();
    let hooks = EngineHooks::default();
    hooks.die_before_commit.store(true, Ordering::SeqCst);
    let mut before = Host::ready(
        &fixture.dir,
        &fixture.fakes,
        Opts {
            hooks,
            ..Opts::default()
        },
    )
    .await;
    let now = now_ms();
    let schedule = schedule_for(
        &before,
        Frequency::Once,
        now,
        now + FX.scheduling.interrupted_due_in_ms,
    );
    before.pass_ms(FX.scheduling.interrupted_due_in_ms);
    before.wait_done().await;
    let runs = before.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Started);
    let mut after = fixture.ready().await;
    assert_eq!(
        after.store.run(&runs[0].occurrence).unwrap().unwrap().state,
        RunState::Interrupted
    );
    after.shutdown().await;
    assert!(after.turn_ids(&schedule.conversation_id).is_empty());
    assert!(
        !after
            .seen
            .iter()
            .any(|event| matches!(event, Event::TurnStarted { .. }))
    );
    fixture.assert_intact();
}

#[tokio::test]
async fn a_failed_scheduled_session_import_can_retry_before_dispatch() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    let conversation = first.conversation_id;
    host.switch(RuntimeKind::Hermes).await;
    fixture.fakes.hermes.fail_next_import();
    let now = now_ms();
    schedule_in(
        &host,
        &conversation,
        Frequency::Once,
        now,
        now + FX.scheduling.retry_due_in_ms,
    );
    host.pass_ms(FX.scheduling.retry_due_in_ms);
    host.wait_logged("failed: EVY couldn't open this chat in Hermes: ")
        .await;
    host.clock.advance(
        evy_host::config::Settings::defaults()
            .engine()
            .scheduler
            .setup_retry,
    );
    wait_until("scheduled turn finished after retry", || {
        host.turn_ids(&conversation).len() == 2
    })
    .await;
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(matches!(runs[0].state, RunState::Completed { .. }));
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn schedule_tools_act_for_the_turn_that_calls_them_and_outlast_it() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let (tools, data) = (&FX.tools, &FX.schedule_tools);
    let statuses = &data.statuses;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let time = host.call_tool(&tools.time, json!({})).await.unwrap();
    assert!(time["utc"].as_str().unwrap().ends_with('Z'));
    assert!(time.get("local").is_some() && time.get("time_zone").is_some());

    // EVY supplies the chat the schedule belongs to. The model supplies the prompt and time.
    let weekly = data.weekly.clone();
    let created = host.call_tool(&tools.create, weekly.clone()).await;
    let created = created.unwrap();
    let id = created["schedule"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["schedule"]["conversation_id"], chat);
    assert_eq!(created["schedule"]["prompt"], data.weekly_prompt.as_str());
    assert_eq!(created["next_due_utc"], data.weekly_next_due_utc.as_str());
    // A model that repeats the call gets the first answer, not a second schedule.
    let repeated = host.call_tool(&tools.create, weekly).await;
    assert_eq!(repeated.unwrap(), created);
    let listed = host.call_tool(&tools.list, json!({})).await.unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let by_id = json!({"id": id});
    // A call of a runtime that was stopped cannot act in this turn.
    host.observed.hook.shift_stamp(-1, 0);
    let other = host.call_tool(&tools.pause, by_id.clone()).await;
    assert!(other.unwrap_err().contains("no longer active"));
    let untouched = host.store.schedule(&id).unwrap().unwrap();
    assert_eq!(json!(untouched.status), statuses.active.as_str());
    host.observed.hook.shift_stamp(1, 0);
    let missing = host
        .call_tool(&tools.pause, json!({"id": data.missing_id}))
        .await;
    assert!(missing.unwrap_err().contains("does not exist"));
    let vague = data.vague.clone();
    assert!(host.call_tool(&tools.create, vague).await.is_err());

    // Pausing cancels a run that is still queued behind this turn.
    let queued = host.call_tool(&tools.run, by_id.clone()).await;
    assert!(queued.unwrap()["queued"]["manual_id"].is_string());
    assert_eq!(host.store.requested_runs().unwrap().len(), 1);
    let paused = host.call_tool(&tools.pause, by_id.clone()).await;
    assert_eq!(paused.unwrap()["status"], statuses.paused.as_str());
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Skipped);
    let queued = host.call_tool(&tools.run, by_id.clone()).await;
    assert!(queued.unwrap_err().contains("no longer active"));
    // Only an immediate repeat is answered from memory: each of these reaches the schedule.
    for (tool, status) in [
        (&tools.resume, &statuses.active),
        (&tools.pause, &statuses.paused),
        (&tools.resume, &statuses.active),
    ] {
        let changed = host.call_tool(tool, by_id.clone()).await.unwrap();
        assert_eq!(changed["status"], status.as_str());
        let saved = host.store.schedule(&id).unwrap().unwrap();
        assert_eq!(json!(saved.status), status.as_str());
    }

    let mut daily = data.daily.clone();
    let missing_id = host.call_tool(&tools.update, daily.clone()).await;
    assert!(missing_id.unwrap_err().contains("requires an id"));
    daily["id"] = json!(data.missing_id);
    let unknown_id = host.call_tool(&tools.update, daily.clone()).await;
    assert!(unknown_id.unwrap_err().contains("does not exist"));
    daily["id"] = json!(id);
    let create_with_id = host.call_tool(&tools.create, daily.clone()).await;
    assert!(create_with_id.unwrap_err().contains("unknown field `id`"));
    let edited = host.call_tool(&tools.update, daily).await.unwrap();
    assert_eq!(edited["schedule"]["id"], id.as_str());
    assert_eq!(edited["schedule"]["revision"], data.edited_revision);
    assert_eq!(edited["schedule"]["conversation_id"], chat);
    let removed = host.call_tool(&tools.remove, by_id).await;
    assert_eq!(removed.unwrap()["status"], statuses.removed.as_str());
    let listed = host.call_tool(&tools.list, json!({})).await.unwrap();
    assert_eq!(listed, json!([]));

    // A tool's effect is saved when the tool replies. Stopping the turn keeps it, with the chat
    // it belongs to, even though this first turn is never saved.
    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    let list = host.call_tool(&tools.list, json!({})).await;
    assert_eq!(list.unwrap_err(), "This tool needs an active EVY turn");
    assert!(host.turn_ids(&chat).is_empty());
    assert!(host.store.conversation(&chat).unwrap().is_some());
    let schedule = host.store.schedule(&id).unwrap().unwrap();
    assert_eq!(schedule.status, ScheduleStatus::Removed);
    assert_eq!(schedule.prompt, data.daily["prompt"].as_str().unwrap());
    assert_eq!(schedule.revision, data.removed_revision);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_scheduled_turn_can_list_schedules_but_not_change_them() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let tools = &FX.tools;
    let schedule = scheduled_turn(&mut host).await;
    let chat = schedule.conversation_id.clone();
    host.wait_chunk(&chat).await;

    let listed = host.call_tool(&tools.list, json!({})).await.unwrap();
    assert_eq!(listed[0]["id"], schedule.id.as_str());
    let by_id = json!({"id": schedule.id});
    let another = FX.schedule_tools.another.clone();
    for (tool, arguments) in [
        (&tools.pause, by_id.clone()),
        (&tools.remove, by_id.clone()),
        (&tools.update, by_id.clone()),
        (&tools.run, by_id),
        (&tools.create, another),
    ] {
        let refused = host.call_tool(tool, arguments).await.unwrap_err();
        assert!(
            refused.contains("scheduled turn cannot"),
            "{tool}: {refused}"
        );
    }

    fixture.fakes.pi.release_turns().unwrap();
    wait_until("the scheduled reply is saved", || {
        host.turn_ids(&chat).len() == 1
    })
    .await;
    assert_eq!(host.store.schedules().unwrap(), [schedule]);
    assert_eq!(host.store.runs().unwrap().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}
