//! What EVY says and asks in a conversation: where it is kept, and what an answer to it does.

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::schedule::RunState;

use super::approval_models::{NoScore, failing_classifier, unchecked};
use super::hooks::hook_steps;
use super::schedules::{answer, asked, hourly_missed};
use super::support::live::own_stop_error;
use super::*;

/// A notice of `text` in the chat `conversation_id`, written at `at`.
fn notice(conversation_id: &str, text: &str, at: i64) -> EvyMessage {
    EvyMessage {
        id: new_id(),
        revision: 1,
        conversation_id: conversation_id.to_owned(),
        created_at_ms: at,
        kind: MessageKind::Notice,
        subject: text.to_owned(),
        text: text.to_owned(),
        progress: None,
        buttons: Vec::new(),
        details: None,
        open: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_loads_with_its_conversation_in_time_order() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = host.plant().await;
    let between = notice(
        &chat,
        "between the turns",
        host.saved_turns(&chat)[0].started_at_ms + 1,
    );
    let mut after = notice(&chat, "after them", now_ms() + FX.scheduling.missed.hour_ms);
    after.buttons = vec![MessageButton::answer("again", "Try again")];
    after.progress = Some("a line".to_owned());
    after.details = Some("the raw error".to_owned());
    after.open = true;
    host.prompt(Some(&chat), &FX.recall.code.ask).await.ok();
    for message in [&after, &between, &notice("elsewhere", "not here", 1)] {
        host.store.save_message(message).unwrap();
    }
    let opened = host.open(&chat).await;
    assert_eq!(opened.messages, [between, after]);
    let started: Vec<i64> = opened.turns.iter().map(|turn| turn.started_at_ms).collect();
    assert!(started[0] < opened.messages[0].created_at_ms);
    assert!(started[1] < opened.messages[1].created_at_ms);
    host.shutdown().await;
    drop(host);

    let mut host = fixture.ready().await;
    assert_eq!(host.open(&chat).await, opened);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Sync sends what the feed announces and what `records` holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_stays_on_this_host() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, ..) = synced_pair(tmp.path(), None, None).await;
    let chat = a.plant().await;
    let mut feed = a.store.subscribe();
    let records = a.store.counts().unwrap().records;
    let said = notice(&chat, "only here", now_ms());
    a.store.save_message(&said).unwrap();
    assert!(feed.try_recv().is_err(), "sync was told");
    assert_eq!(a.store.counts().unwrap().records, records);

    // What is written after it arrives, and it does not.
    a.prompt(Some(&chat), &FX.recall.code.ask).await.ok();
    wait_until("both turns are on the other computer", || {
        b.turn_ids(&chat).len() == 2
    })
    .await;
    assert_eq!(b.open(&chat).await.messages, []);
    assert_eq!(a.open(&chat).await.messages, [said]);
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_with_no_conversation_starts_a_new_local_one() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let earlier = host.plant().await;
    let said = notice(&new_id(), "EVY is ready.", now_ms() + 1);
    host.store.save_message(&said).unwrap();
    let chat = said.conversation_id.clone();

    let listed = host.list().await;
    let ids: Vec<&str> = listed.iter().map(|chat| chat.id.as_str()).collect();
    assert_eq!(ids, [chat.as_str(), &earlier], "the latest is first");
    assert_eq!(listed[0].title, REPAIR_TEXT.messages.conversation);
    assert_eq!(listed[0].turn_count, 0);
    let opened = host.open(&chat).await;
    assert_eq!((opened.title, opened.turns.len()), (None, 0));
    assert_eq!(opened.messages, [said]);
    assert!(host.store.conversation(&chat).unwrap().is_none());

    // It is a chat like any other once I type in it.
    host.prompt(Some(&chat), &FX.prompts.greeting).await.ok();
    let listed = host.list().await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let saved = listed.iter().find(|listed| listed.id == chat).unwrap();
    assert_eq!(saved.title, FX.prompts.greeting);
    assert_eq!(host.open(&chat).await.messages.len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

/// EVY can never check a step, and no part is at fault.
pub(super) fn uncheckable() -> Opts {
    Opts {
        hooks: EngineHooks {
            no_classifier_inputs: Arc::new(true.into()),
            ..EngineHooks::default()
        },
        ..Opts::default()
    }
}

/// A host whose task in the returned chat ended since a step of it could not be checked.
async fn refused_unchecked() -> (HostFixture, Host, String) {
    let (fixture, mut host) = approval_host(uncheckable()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let reply = hook.ask("write", call("workspace_write")).await.unwrap();
    assert!(denied(&reply.unwrap(), reason("unavailable")));
    (fixture, host, chat)
}

#[tokio::test]
async fn a_step_1_refusal_shows_as_a_notice_in_its_conversation() {
    let (fixture, mut host, chat) = refused_unchecked().await;
    let ended = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let Event::TurnFailed { error, said, .. } = ended else {
        panic!("{ended:?}");
    };
    assert!(said, "the reply says it too");
    let told: Vec<EvyMessage> = (host.seen.iter())
        .filter_map(|e| match e {
            Event::MessageChanged(message) => Some(message.clone()),
            _ => None,
        })
        .collect();
    let [notice] = told.as_slice() else {
        panic!("{told:?}");
    };
    assert_eq!((notice.kind, &notice.text), (MessageKind::Notice, &error));
    assert!(!notice.open && notice.buttons.is_empty(), "{notice:?}");
    assert_eq!(host.snap().messages, []);
    // The task is saved nowhere, and what ended it is.
    assert!(host.turn_ids(&chat).is_empty());
    host.shutdown().await;
    drop(host);
    let mut host = fixture.ready().await;
    assert_eq!(host.open(&chat).await.messages, told);

    // A reply that I stop, or that is refused before it starts, says so itself.
    fixture.fakes.pi.hold_turns().unwrap();
    let (chat, _hook) = host.streaming(&FX.approvals.prompt).await;
    host.send(Command::CancelTurn);
    let ended = host.wait_event(|e| is_turn_end(e, &chat)).await;
    assert!(matches!(ended, Event::TurnFailed { said: false, .. }));
    assert_eq!(host.open(&chat).await.messages, []);
    host.shutdown().await;
}

/// The agent starts the step that EVY refused, and EVY stops the agent: the notice does not say that.
#[tokio::test]
async fn a_reply_that_ended_for_another_reason_than_its_notice_says_gives_its_own() {
    let kind = RuntimeKind::Hermes;
    let opts = Opts {
        runtime: Some(kind),
        ..uncheckable()
    };
    let fixture = HostFixture::new();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let steps = &FAKE.hook.steps;
    let refused_then_run = hook_steps(&[&steps.check, &steps.start]);
    let chat = host.begin(None, &refused_then_run).await;
    let ended = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let Event::TurnFailed { error, said, .. } = ended else {
        panic!("{ended:?}");
    };
    assert_eq!(error, own_stop_error("unchecked", kind));
    assert!(!said, "no message says why the reply ended");
    let notices = host.open(&chat).await.messages;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].text, unchecked("inputs"));
    host.shutdown().await;
}

/// Not the words of what failed, which are for the log.
#[tokio::test]
async fn a_reason_shown_to_me_comes_from_the_fixed_list() {
    let (_fixture, mut host, chat) = refused_unchecked().await;
    host.wait_event(|e| is_turn_end(e, &chat)).await;
    let said = host.open(&chat).await.messages;
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].text, unchecked("inputs"));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_cannot_be_saved_stops_evy() {
    let opts = Opts {
        classifier: failing_classifier(NoScore::Failed).0,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (_chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let _fault = WriteFault::on(&db, "evy_messages", &[Write::Insert]);
    let step = hook.ask("write", call("workspace_write"));
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    // EVY can close before it answers the step, which the runtime takes as a refusal.
    if let Some(reply) = step.await.unwrap() {
        assert!(denied(&reply, reason("paused")), "{reply}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_survives_a_restart_and_waits_with_no_time_limit() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = now_ms() - FX.scheduling.missed.extra_ms;
    let schedule = schedule_for(&host, Frequency::Once, first, first);
    let question = asked(&mut host).await;
    // Days pass, and the schedules are looked at again.
    let hours = FX.scheduling.missed.hours;
    host.pass_ms(hours * FX.scheduling.missed.hour_ms);
    let now = now_ms();
    let later = schedule_for(&host, Frequency::Once, now, now);
    host.wait_snap("the other question", |s| s.messages.len() == 2)
        .await;
    assert_eq!(host.snap().messages[0], question);
    host.shutdown().await;
    drop(host);

    // It is asked again, in the same place, once EVY is ready.
    let mut host = fixture.ready().await;
    let both = host.wait_snap("both questions", |s| s.messages.len() == 2);
    assert_eq!(both.await.messages[0], question);
    host.send(answer(&question, "run"));
    wait_until("the run I asked for is saved", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    let snap = host.wait_snap("it is closed", |s| s.messages.len() == 1);
    assert_eq!(snap.await.messages[0].subject, later.version);
    host.shutdown().await;
}

/// Sends `late`, which comes too late or is no answer, and waits until EVY has seen it.
async fn send_in_vain(host: &mut Host, late: Command) {
    host.send(late);
    host.wait_event(|e| matches!(e, Event::Log(line) if line.message.contains("came too late")))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_acts_once_and_a_second_click_does_nothing() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let schedule = hourly_missed(&host, 1);
    let question = asked(&mut host).await;
    host.send(answer(&question, "skip"));
    send_in_vain(&mut host, answer(&question, "skip")).await;
    send_in_vain(&mut host, answer(&question, "run")).await;
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Skipped);
    let kept = host.store.messages_of(&schedule.conversation_id).unwrap();
    assert_eq!(kept.len(), 1);
    assert!(!kept[0].open);
    host.shutdown().await;
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_to_a_closed_message_does_nothing() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let mut closed = notice(&new_id(), "It is over.", now_ms());
    closed.buttons = vec![MessageButton::answer("run", "Run")];
    host.store.save_message(&closed).unwrap();
    send_in_vain(&mut host, answer(&closed, "run")).await;
    let chat = &closed.conversation_id;
    assert_eq!(host.store.messages_of(chat).unwrap(), [closed.clone()]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_is_not_one_of_its_buttons_does_nothing() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    hourly_missed(&host, 1);
    let question = asked(&mut host).await;
    send_in_vain(&mut host, answer(&question, "again")).await;
    assert_eq!(host.snap().messages, [question]);
    assert_eq!(host.store.runs().unwrap(), []);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_to_an_older_revision_does_nothing() {
    let fixture = HostFixture::new();
    let host = fixture.ready().await;
    // As a question that was rewritten before the restart.
    let mut asking = notice(&new_id(), "Shall I?", now_ms());
    asking.revision = 2;
    asking.open = true;
    asking.buttons = vec![MessageButton::answer("yes", "Yes")];
    host.store.save_message(&asking).unwrap();
    let mut host = {
        let mut host = host;
        host.shutdown().await;
        drop(host);
        fixture.ready().await
    };
    let older = EvyMessage {
        revision: 1,
        ..asking.clone()
    };
    send_in_vain(&mut host, answer(&older, "yes")).await;
    assert_eq!(host.snap().messages, [asking]);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_that_changes_is_asked_in_a_new_message() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = hourly_missed(&host, 1).conversation_id;
    let first = asked(&mut host).await;
    let turn = host.prompt(Some(&chat), &FX.prompts.greeting).await;
    assert!(turn.error.is_none(), "{turn:?}");
    host.pass_ms(FX.scheduling.missed.hour_ms);
    let changed = host.wait_snap("the second missed run", |s| {
        s.messages.iter().any(|message| message.id != first.id)
    });
    let changed = changed.await.messages.remove(0);
    assert_ne!(changed.text, first.text);
    // The old one stays where it was, before the turn, with nothing left to press.
    let opened = host.open(&chat).await;
    let closed = EvyMessage {
        open: false,
        ..first
    };
    let began = opened.turns[0].started_at_ms;
    assert!(closed.created_at_ms <= began && began < changed.created_at_ms);
    assert_eq!(opened.messages, [closed, changed]);
    host.shutdown().await;
}
