//! Runs that came due while a host could not run them: they are offered after the fix, once, when no
//! other computer ran them, and none starts by itself.

use evy_contracts::messages::MessageKind;
use evy_contracts::parts::REPAIR_TEXT;
use evy_host::log::LogSink;
use evy_host::model::NoopModelManager;
use evy_host::sync::{SchedulerOffer, SyncService};

use super::*;
use crate::pausing::Model;
use crate::peers::{dialing, synced_pair_of};

/// A one-time schedule that came due a millisecond ago on the clock of `host`, which was not moved
/// before. A host that is fixed within this very millisecond was still blocked when it came due.
fn comes_due(host: &Host) -> Schedule {
    let (now, due_in) = (now_ms(), FX.scheduling.scheduled_tool_due_in_ms);
    let schedule = schedule_for(host, Frequency::Once, now, now + due_in);
    host.pass_ms(due_in + 1);
    schedule
}

fn an_hour() -> Duration {
    Duration::from_millis(u64::try_from(FX.scheduling.missed.hour_ms).unwrap())
}

/// The schedules are looked at when the test moves the clock by [`an_hour`].
fn looked_at_by_hand(o: &mut Operational) {
    o.timing.scheduler.offline_gap = 3 * an_hour();
    o.timing.scheduler.tick = an_hour();
}

/// A model that a test breaks, and a host on it that names an absent computer at once.
fn breakable_opts(adjust: impl FnOnce(&mut Operational)) -> (Model, Opts) {
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..Opts::tuned(|o| {
            o.timing.scheduler.peer_startup_grace =
                Duration::from_millis(FX.scheduling.missed.peer_grace_ms);
            adjust(o);
        })
    };
    (Model(model), opts)
}

/// A host alone, and its model.
async fn alone() -> (HostFixture, Model, Host) {
    alone_with(|_| {}).await
}

async fn alone_with(adjust: impl FnOnce(&mut Operational)) -> (HostFixture, Model, Host) {
    let fixture = HostFixture::new();
    let (model, opts) = breakable_opts(adjust);
    let host = Box::pin(Host::ready(&fixture.dir, &fixture.fakes, opts)).await;
    (fixture, model, host)
}

impl Host {
    async fn blocked_by(&mut self, model: &Model) {
        model.breaks();
        self.wait_snap("EVY is blocked", |s| s.blocked.is_some())
            .await;
    }

    async fn fixed_by(&mut self, model: &Model) {
        model.works();
        self.wait_snap("EVY is fixed", |s| s.blocked.is_none())
            .await;
    }

    /// Its other computers have answered since the fix, and it looked at the schedules.
    async fn stands(&mut self, eligible: usize) {
        self.wait_snap("the host is ranked", |s| {
            matches!(s.schedule_rank, ScheduleRank::Ranked { eligible: n, .. } if n == eligible)
        })
        .await;
    }

    /// The open question about a missed run, once it is another than `old`.
    async fn asked_instead_of(&mut self, old: &EvyMessage) -> EvyMessage {
        let other = |s: &HostSnapshot| s.messages.first().is_some_and(|m| m.id != old.id);
        let snap = self.wait_snap("another question", other).await;
        assert_eq!(snap.messages.len(), 1);
        snap.messages[0].clone()
    }

    /// Whether this host started a scheduled run, as far as its events were read.
    fn started_a_run(&self) -> bool {
        let run = |e: &Event| {
            matches!(
                e,
                Event::TurnStarted {
                    scheduled: true,
                    ..
                }
            )
        };
        self.seen.iter().any(run)
    }

    /// Whether it asked about a missed run, as far as its events were read.
    fn asked_about_a_run(&self) -> bool {
        let question =
            |e: &Event| matches!(e, Event::MessageChanged(m) if m.kind == MessageKind::MissedRun);
        self.seen.iter().any(question)
    }
}

/// The block begins and ends between two looks at the schedules.
#[tokio::test]
async fn a_run_due_while_blocked_is_offered_and_not_started() {
    let (fixture, model, mut host) = alone_with(looked_at_by_hand).await;
    host.blocked_by(&model).await;
    let schedule = comes_due(&host);
    host.fixed_by(&model).await;
    host.clock.advance(an_hour());
    let question = asked(&mut host).await;
    assert_eq!(question.subject, schedule.version);
    assert_eq!(question.conversation_id, schedule.conversation_id);
    // It names the prompt last: there is no other computer to speak of.
    let prompt = format!("“{}”.", FX.schedule.prompt);
    assert!(question.text.ends_with(&prompt), "{}", question.text);
    assert_eq!(host.snap().active_turn, None);
    assert_eq!(host.store.runs().unwrap(), []);

    host.send(answer(&question, "run"));
    host.wait_snap("it is answered", |s| s.messages.is_empty())
        .await;
    host.clock.advance(an_hour());
    wait_until("the run I asked for is saved", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_run_due_during_a_switch_is_offered_and_not_started() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    let schedule = comes_due(&host);
    fixture.fakes.pi.release_turns().unwrap();
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(asked(&mut host).await.subject, schedule.version);
    host.shutdown().await;
    assert!(!host.started_a_run());
    assert_eq!(host.store.runs().unwrap(), []);
}

#[tokio::test]
async fn a_run_due_after_the_fix_goes_out_by_itself() {
    let (_fixture, model, mut host) = alone().await;
    host.blocked_by(&model).await;
    host.fixed_by(&model).await;
    let schedule = comes_due(&host);
    wait_until("the run is saved", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    host.shutdown().await;
    assert!(!host.asked_about_a_run());
}

#[tokio::test]
async fn a_run_due_while_busy_with_a_task_runs_late_with_no_question() {
    let (fixture, _model, mut host) = alone().await;
    fixture.fakes.pi.hold_turns().unwrap();
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let schedule = comes_due(&host);
    // The host looks at the schedules, and is not one to run them.
    host.wait_snap("busy", |s| s.schedule_rank == ScheduleRank::NotEligible)
        .await;
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
    fixture.fakes.pi.release_turns().unwrap();
    wait_until("the late run is saved", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    host.shutdown().await;
    assert!(!host.asked_about_a_run());
}

#[tokio::test]
async fn a_blocked_host_shows_no_missed_run() {
    let (_fixture, model, mut host) = alone().await;
    hourly_missed(&host, 1);
    let question = asked(&mut host).await;
    model.breaks();
    let blocked = |s: &HostSnapshot| s.blocked.is_some();
    let messages = host.wait_snap("EVY is blocked", blocked).await.messages;
    assert!(messages.iter().all(|m| m.kind == MessageKind::Fix));
    host.fixed_by(&model).await;
    assert_eq!(asked(&mut host).await, question, "it is the same question");
    host.shutdown().await;
}

/// A look at the runs that read nothing must not find that nothing ran.
#[tokio::test]
async fn a_failed_schedule_read_stops_evy_and_offers_nothing() {
    let (fixture, model, mut host) = alone().await;
    host.blocked_by(&model).await;
    comes_due(&host);
    let db = rusqlite::Connection::open(store_file(&fixture, StartPart::ChatStore)).unwrap();
    db.execute_batch("ALTER TABLE schedule_runs RENAME TO unreadable")
        .unwrap();
    model.works();
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.starts_with("checking schedules"), "{failure}");
    assert_eq!(host.store.open_messages().unwrap(), []);
    assert!(!host.asked_about_a_run() && !host.started_a_run());
}

/// Two connected hosts, each on a model of its own. B is elected when both can run a schedule.
struct Pair {
    _temp: tempfile::TempDir,
    a: Host,
    b: Host,
    fakes_b: Fakes,
    dir_a: PathBuf,
    dir_b: PathBuf,
    model_a: Model,
    model_b: Model,
}

async fn pair() -> Pair {
    pair_with(|_| {}).await
}

/// `adjust` is for A.
async fn pair_with(adjust: impl FnOnce(&mut Operational)) -> Pair {
    let temp = tempfile::tempdir().unwrap();
    let (model_a, mut opts_a) = breakable_opts(adjust);
    let (model_b, mut opts_b) = breakable_opts(|_| {});
    opts_a.hooks.host_rank = Some(HostRank::default());
    opts_b.hooks.host_rank = Some(HostRank {
        plugged_in: true,
        ..HostRank::default()
    });
    let (a, b, _, fakes_b, dir_a, dir_b) =
        Box::pin(synced_pair_of(temp.path(), opts_a, opts_b)).await;
    Pair {
        _temp: temp,
        a,
        b,
        fakes_b,
        dir_a,
        dir_b,
        model_a,
        model_b,
    }
}

impl Pair {
    /// A schedule that both hosts hold comes due on both clocks.
    async fn comes_due(&self) -> Schedule {
        let due_in = FX.scheduling.missed.extra_ms;
        let schedule = self.schedule(now_ms() + due_in).await;
        self.a.pass_ms(due_in);
        self.b.pass_ms(due_in);
        schedule
    }

    async fn schedule(&self, due: i64) -> Schedule {
        let schedule = schedule_for(&self.a, Frequency::Once, now_ms(), due);
        wait_until("B has the schedule", || {
            self.b.store.schedule(&schedule.id).unwrap().is_some()
        })
        .await;
        schedule
    }

    async fn lose_b(&mut self) {
        self.b.shutdown().await;
        let gone = |s: &HostSnapshot| s.peers[0].state != PeerState::Connected;
        self.a.wait_snap("B is gone", gone).await;
    }

    async fn b_is_back(&mut self) {
        let here = |s: &HostSnapshot| s.peers[0].state == PeerState::Connected;
        self.a.wait_snap("B is back", here).await;
    }

    /// B connects again and makes no offer, as at the start of any session.
    async fn b_only_connects(&mut self) -> SyncService {
        lock_released(&self.dir_b, "B's lock").await;
        let key = DataLayout::new(&self.dir_b).load_or_create_secret_key();
        let opts = dialing(&self.dir_a, Opts::default());
        let sync = SyncService::start(
            key.unwrap(),
            self.b.store.clone(),
            opts.sync,
            LogSink::discard(),
        );
        let sync = sync.await.unwrap();
        for (id_a, addrs) in &opts.peer_addrs {
            sync.add_static_addrs(id_a, addrs).unwrap();
            sync.add_peer(id_a).unwrap();
        }
        self.b_is_back().await;
        sync
    }

    async fn close(mut self) {
        self.a.shutdown().await;
        self.b.shutdown().await;
        assert_intact(&self.dir_a);
        assert_intact(&self.dir_b);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_a_peer_made_while_this_host_was_blocked_is_not_offered() {
    let mut pair = pair().await;
    pair.a.blocked_by(&pair.model_a).await;
    let chat = pair.comes_due().await.conversation_id;
    wait_until("B ran it", || pair.b.turn_ids(&chat).len() == 1).await;
    pair.a.fixed_by(&pair.model_a).await;
    pair.a.stands(2).await;
    assert_eq!(pair.a.snap().messages, []);
    assert_eq!(pair.a.turn_ids(&chat), pair.b.turn_ids(&chat));
    pair.a.shutdown().await;
    assert!(!pair.a.asked_about_a_run() && !pair.a.started_a_run());
    pair.b.shutdown().await;
}

/// The grace is for a computer that is not there: it never passes in a test that uses this.
fn long_grace(o: &mut Operational) {
    o.timing.scheduler.peer_startup_grace = an_hour();
}

/// The other computer is connected, and blocked so that this one is elected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missed_run_is_asked_about_at_once_when_every_computer_is_connected() {
    let mut pair = pair_with(long_grace).await;
    pair.b.blocked_by(&pair.model_b).await;
    pair.a.blocked_by(&pair.model_a).await;
    let schedule = pair.comes_due().await;
    pair.a.fixed_by(&pair.model_a).await;
    let question = asked(&mut pair.a).await;
    assert_eq!(question.subject, schedule.version);
    let none_ran = &REPAIR_TEXT.missed_run.none_ran.one;
    assert!(question.text.ends_with(none_ran), "{}", question.text);
    pair.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_due_after_the_fix_starts_at_once_when_every_computer_is_connected() {
    let mut pair = pair_with(long_grace).await;
    pair.b.blocked_by(&pair.model_b).await;
    pair.a.blocked_by(&pair.model_a).await;
    pair.a.fixed_by(&pair.model_a).await;
    let chat = pair.comes_due().await.conversation_id;
    wait_until("A ran it", || pair.a.turn_ids(&chat).len() == 1).await;
    assert!(!pair.a.asked_about_a_run());
    pair.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_absent_computer_has_the_grace_to_connect_after_a_block() {
    let mut pair = pair_with(|o| {
        long_grace(o);
        // The test passes the grace in one step, which is no time offline.
        o.timing.scheduler.offline_gap = 3 * an_hour();
    })
    .await;
    pair.lose_b().await;
    pair.a.blocked_by(&pair.model_a).await;
    let (now, due_in) = (now_ms(), FX.scheduling.missed.extra_ms);
    let missed = schedule_for(&pair.a, Frequency::Once, now, now + due_in);
    let live = schedule_for(&pair.a, Frequency::Once, now, now + 2 * due_in);
    pair.a.pass_ms(due_in + 1);
    pair.a.fixed_by(&pair.model_a).await;
    pair.a.pass_ms(due_in);
    pair.a
        .wait_snap("A waits for B", |s| {
            s.schedule_rank == ScheduleRank::WaitingForPeers
        })
        .await;
    pair.a.clock.advance(an_hour());

    let question = asked(&mut pair.a).await;
    assert_eq!(question.subject, missed.version);
    assert!(question.text.contains(&FX.hosts.b), "{}", question.text);
    let chat = &live.conversation_id;
    wait_until("A ran the other", || pair.a.turn_ids(chat).len() == 1).await;
    let ran = pair.a.store.turn_rows(chat).unwrap()[0].turn.started_at_ms;
    let grace_over = now + FX.scheduling.missed.hour_ms;
    assert!(question.created_at_ms >= grace_over, "asked too early");
    assert!(ran >= grace_over, "ran too early");
    pair.a.shutdown().await;
}

/// The other computer was able at the due time, and busy: it can still run it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovering_host_that_wins_the_election_does_not_start_a_run_an_able_peer_left() {
    let mut pair = pair().await;
    pair.fakes_b.hermes.hold_turns().unwrap();
    let busy = pair.b.begin(None, &FX.prompts.long).await;
    pair.b.wait_chunk(&busy).await;
    pair.a.blocked_by(&pair.model_a).await;
    let schedule = pair.comes_due().await;
    pair.a.fixed_by(&pair.model_a).await;
    assert_eq!(asked(&mut pair.a).await.subject, schedule.version);
    pair.a.stands(1).await;
    assert_eq!(pair.a.store.runs().unwrap(), []);
    assert_eq!(pair.a.snap().active_turn, None);

    // It runs it after its task, and that takes the question back.
    pair.fakes_b.hermes.release_turns().unwrap();
    pair.a
        .wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    let chat = &schedule.conversation_id;
    wait_until("B ran it", || pair.b.turn_ids(chat).len() == 1).await;
    pair.a.shutdown().await;
    assert!(!pair.a.started_a_run());
    pair.b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_hosts_blocked_at_the_due_time_offer_it_and_start_nothing() {
    let mut pair = pair().await;
    pair.a.blocked_by(&pair.model_a).await;
    pair.b.blocked_by(&pair.model_b).await;
    let schedule = pair.comes_due().await;
    let chat = &schedule.conversation_id;
    pair.a.fixed_by(&pair.model_a).await;
    let on_a = asked(&mut pair.a).await;
    pair.b.fixed_by(&pair.model_b).await;
    let on_b = asked(&mut pair.b).await;
    assert_eq!(
        (&on_a.subject, &on_b.subject),
        (&schedule.version, &schedule.version)
    );
    let none_ran = &REPAIR_TEXT.missed_run.none_ran.one;
    assert!(on_a.text.ends_with(none_ran), "{}", on_a.text);
    assert!(on_b.text.ends_with(none_ran), "{}", on_b.text);
    pair.a.stands(2).await;
    pair.b.stands(2).await;
    assert_eq!(pair.a.store.runs().unwrap(), []);
    assert_eq!(pair.b.store.runs().unwrap(), []);

    pair.a.send(answer(&on_a, "run"));
    for host in [&mut pair.a, &mut pair.b] {
        host.wait_snap("the question is closed", |s| s.messages.is_empty())
            .await;
    }
    wait_until("both have the one turn", || {
        let turns = pair.a.turn_ids(chat);
        turns.len() == 1 && turns == pair.b.turn_ids(chat)
    })
    .await;
    assert_eq!(pair.a.store.runs().unwrap().len(), 1);
    pair.close().await;
}

/// The other computer ran it while the two could not reach each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_that_arrives_after_the_fix_withdraws_the_offer() {
    let mut pair = pair().await;
    let due_in = FX.scheduling.missed.extra_ms;
    let schedule = pair.schedule(now_ms() + due_in).await;
    let chat = &schedule.conversation_id;
    let id_b = pair.b.snap().host_id;
    pair.lose_b().await;
    pair.a.blocked_by(&pair.model_a).await;
    pair.a.pass_ms(due_in);

    let offline = Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..Opts::default()
    };
    pair.b = Box::pin(restart(&pair, offline)).await;
    pair.b.pass_ms(due_in);
    wait_until("B ran it", || pair.b.turn_ids(chat).len() == 1).await;
    pair.b.shutdown().await;

    pair.a.fixed_by(&pair.model_a).await;
    let question = asked(&mut pair.a).await;
    let texts = &REPAIR_TEXT.missed_run;
    let values = [("computers", &*FX.hosts.b), ("run", &texts.run)];
    let unreached = fill(&texts.unreached.one, &values);
    assert!(question.text.ends_with(&unreached), "{}", question.text);

    let opts = dialing(&pair.dir_a, breakable_opts(|_| {}).1);
    pair.b = Box::pin(restart(&pair, opts)).await;
    pair.b_is_back().await;
    pair.a
        .wait_snap("the question is closed", |s| s.messages.is_empty())
        .await;
    wait_until("A has B's turn", || pair.a.turn_ids(chat).len() == 1).await;
    pair.a.stands(2).await;
    assert_eq!(pair.a.snap().messages, []);
    // Nothing was asked in its place while B's run was on its way.
    let closed = EvyMessage {
        open: false,
        ..question
    };
    assert_eq!(pair.a.store.messages_of(chat).unwrap(), [closed]);
    assert_eq!(pair.a.store.turn_rows(chat).unwrap()[0].origin, id_b);
    pair.a.shutdown().await;
    assert!(!pair.a.started_a_run());
    pair.b.shutdown().await;
}

/// B starts anew on `opts`.
async fn restart(pair: &Pair, opts: Opts) -> Host {
    lock_released(&pair.dir_b, "B's lock").await;
    Host::ready(&pair.dir_b, &pair.fakes_b, opts).await
}

/// The offer that A, able to run schedules, made after the one of `last`, once `b` has it.
async fn offered(b: &SyncService, last: &str) -> (String, SchedulerOffer) {
    let offer = || {
        let mut offers = b.scheduler_peers().into_iter();
        offers.find_map(|(a, offer)| Some((a, offer?)))
    };
    let new =
        |(_, offer): &(String, SchedulerOffer)| offer.rank.is_some() && offer.generation != last;
    wait_until("A's offer is with B", || offer().as_ref().is_some_and(new)).await;
    offer().unwrap()
}

/// `b`, which only connected, says that it has `offer` of `a`: what it ran is with `a` by then.
fn answers(b: &SyncService, (a, offer): &(String, SchedulerOffer)) {
    b.advertise_scheduler(SchedulerOffer {
        generation: new_id(),
        seen: BTreeMap::from([(a.clone(), offer.generation.clone())]),
        ..SchedulerOffer::default()
    });
}

/// What a computer said before the fix tells nothing of what it ran since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_waits_for_an_answer_made_since_the_fix() {
    let waits = |s: &HostSnapshot| s.schedule_rank == ScheduleRank::WaitingForPeers;
    let mut pair = pair().await;
    pair.lose_b().await;
    pair.a.stands(1).await;
    let b = pair.b_only_connects().await;
    pair.a.wait_snap("A waits for B", waits).await;
    let before = offered(&b, "").await;
    answers(&b, &before);
    pair.a.stands(1).await;

    pair.a.blocked_by(&pair.model_a).await;
    let schedule = comes_due(&pair.a);
    pair.a.fixed_by(&pair.model_a).await;
    // A looked at the schedules, and B has answered only the offer from before.
    let waiting = pair.a.wait_snap("A waits for B again", waits).await;
    assert_eq!(waiting.messages, []);
    answers(&b, &offered(&b, &before.1.generation).await);
    let question = asked(&mut pair.a).await;
    assert_eq!(question.subject, schedule.version);
    let none_ran = &REPAIR_TEXT.missed_run.none_ran.one;
    assert!(question.text.ends_with(none_ran), "{}", question.text);
    b.shutdown().await;
    pair.a.shutdown().await;
}

/// Each of the two questions is asked again in its own place, until I answer one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_comes_and_goes_leaves_two_questions_in_the_chat() {
    let mut pair = pair().await;
    pair.lose_b().await;
    pair.a.blocked_by(&pair.model_a).await;
    let schedule = comes_due(&pair.a);
    pair.a.fixed_by(&pair.model_a).await;
    let chat = &schedule.conversation_id;
    let unreached = asked(&mut pair.a).await;
    assert!(unreached.text.contains(&FX.hosts.b), "{}", unreached.text);
    let mut none_ran = None::<EvyMessage>;
    for _ in 0..3 {
        let b = pair.b_only_connects().await;
        answers(&b, &offered(&b, "").await);
        let here = pair.a.asked_instead_of(&unreached).await;
        assert_eq!(none_ran.get_or_insert_with(|| here.clone()), &here);
        b.shutdown().await;
        assert_eq!(pair.a.asked_instead_of(&here).await, unreached);
    }
    let none_ran = EvyMessage {
        open: false,
        ..none_ran.unwrap()
    };
    let kept = pair.a.store.messages_of(chat).unwrap();
    assert_eq!(kept, [unreached.clone(), none_ran]);

    // Answered, it stays closed when what it says is true again.
    pair.a.send(answer(&unreached, "skip"));
    // All that EVY did with the first answer is in the events before it refuses the second.
    pair.a.send(answer(&unreached, "skip"));
    pair.a.wait_logged("came too late: skip").await;
    let answered = pair.a.seen.len();
    let b = pair.b_only_connects().await;
    answers(&b, &offered(&b, "").await);
    b.shutdown().await;
    let gone = |s: &HostSnapshot| s.peers[0].state != PeerState::Connected;
    pair.a.wait_snap("B is gone", gone).await;
    // It looks at the schedules while it is blocked, and then once more.
    pair.a.blocked_by(&pair.model_a).await;
    let not_eligible = |s: &HostSnapshot| s.schedule_rank == ScheduleRank::NotEligible;
    pair.a.wait_snap("A is not eligible", not_eligible).await;
    pair.a.fixed_by(&pair.model_a).await;
    pair.a.stands(1).await;
    pair.a.shutdown().await;
    let said = |e: &Event| matches!(e, Event::MessageChanged(m) if m.kind != MessageKind::Fix);
    assert!(!pair.a.seen[answered..].iter().any(said));
}

/// It can have run it, and has not said so yet: EVY takes the question back when it next looks at the
/// schedules, or when I answer before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_waits_for_a_computer_that_connected_since_it_was_asked() {
    for answered in [false, true] {
        let mut pair = pair_with(looked_at_by_hand).await;
        pair.lose_b().await;
        let first = now_ms() - FX.scheduling.missed.extra_ms;
        let chat = schedule_for(&pair.a, Frequency::Once, first, first).conversation_id;
        pair.a.clock.advance(an_hour());
        let question = asked(&mut pair.a).await;
        let b = pair.b_only_connects().await;
        if answered {
            pair.a.send(answer(&question, "run"));
        } else {
            pair.a.clock.advance(an_hour());
        }
        pair.a
            .wait_snap("the question is closed", |s| s.messages.is_empty())
            .await;
        assert_eq!(pair.a.store.runs().unwrap(), []);
        // Nothing was said meanwhile of what that computer ran.
        let closed = EvyMessage {
            open: false,
            ..question
        };
        assert_eq!(pair.a.store.messages_of(&chat).unwrap(), [closed]);
        b.shutdown().await;
        pair.a.shutdown().await;
    }
}
