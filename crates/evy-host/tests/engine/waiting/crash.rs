//! What the stores have of my messages when EVY stops part way, and what the next start makes of it.

use evy_host::runtime::fake::FakeSteering;
use evy_test_support::processes::kill;

use super::*;

/// The id of the turn that started last.
fn turn_id(host: &Host) -> String {
    let Event::TurnStarted { turn_id, .. } = &host.seen[host.started_at] else {
        unreachable!()
    };
    turn_id.clone()
}

/// The agent opens no session, so it cannot have the message yet.
#[tokio::test]
async fn an_idle_send_is_saved_before_the_agent_gets_it() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = fixture.ready().await;
    pi.hold_sessions().unwrap();
    let sent = message(&new_id(), &FX.prompts.greeting);
    host.send_message(&sent);
    host.wait_started().await;
    assert_eq!(saved_line(&fixture.dir), [saved(&sent, true)]);
    assert!(pi.prompted().is_empty());
    host.kill().await;
    drop(host);

    pi.release_sessions().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, std::slice::from_ref(&sent));
    host.echoes_next(&sent).await;
    assert_eq!(pi.prompted().len(), 1);
    host.shutdown().await;
    assert_eq!(saved_line(&fixture.dir), []);
    fixture.assert_intact();
}

/// When the id cannot be written, no session was opened and no task was told of.
#[tokio::test]
async fn the_turn_id_is_on_the_row_before_the_chat_opens() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let fault = WriteFault::on(&db, "waiting_prompts", &[Write::Update]);
    let sent = message(&new_id(), &FX.prompts.greeting);
    host.send_message(&sent);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    let started = |e: &Event| matches!(e, Event::TurnStarted { .. });
    assert!(!host.seen.iter().any(started));
    assert_eq!(host.store.counts().unwrap().runtime_sessions, 0);
    assert_eq!(host.came_back(), [""; 0]);
    drop((fault, host));

    assert_eq!(saved_line(&fixture.dir), [saved(&sent, false)]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.echoes_next(&sent).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// It keeps its id, and the agent gets all I asked for in one prompt.
#[tokio::test]
async fn a_task_and_its_steering_messages_start_again_as_one_task_after_a_crash() {
    let (fixture, mut host, chat) = working(Opts {
        steer: reader("now").0,
        ..Opts::default()
    })
    .await;
    let id = turn_id(&host);
    let elsewhere = message(&new_id(), &FX.prompts.greeting);
    let steering = message(&chat, &FX.prompts.probe);
    host.send_message(&elsewhere);
    host.send_message(&steering);
    host.wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    let task = FX.prompts.long.clone();
    let line = [
        (task.clone(), true),
        saved(&elsewhere, false),
        saved(&steering, true),
    ];
    assert_eq!(saved_line(&fixture.dir), line);
    host.kill().await;
    drop(host);

    let pi = &fixture.fakes.pi;
    pi.release_turns().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let waiting = host.snap().waiting;
    assert_eq!(waiting[0].text, task);
    assert_eq!(waiting[1..], [steering.clone(), elsewhere.clone()]);
    host.wait_started().await;
    assert_eq!(turn_id(&host), id);
    let joined = host
        .wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    assert!(
        matches!(&joined, Event::PromptSteered { message_id, turn_id, .. }
            if *message_id == steering.message_id && *turn_id == id),
        "{joined:?}"
    );
    let reply = host.finish(&chat).await;
    let all = format!("{task}\n\n{}", steering.text);
    assert_eq!(reply.ok(), FAKE.replies.echo(&all));
    host.echoes_next(&elsewhere).await;
    assert_eq!(
        pi.prompted().len(),
        3,
        "one prompt for the task and all that joined it"
    );
    let turns = host.saved_turns(&chat);
    assert_eq!(turns.len(), 1);
    assert_eq!((&turns[0].id, &turns[0].user_text), (&id, &task));
    let steered: Vec<_> = turns[0].steering.iter().map(|m| &m.text).collect();
    assert_eq!(steered, [&steering.text]);
    host.shutdown().await;
    assert_eq!(saved_line(&fixture.dir), []);
    fixture.assert_intact();
}

#[tokio::test]
async fn a_chat_that_cannot_be_read_keeps_its_message_and_blocks() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let db = rusqlite::Connection::open(store_file(&fixture, StartPart::ChatStore)).unwrap();
    let rename = |from: &str, to: &str| {
        db.execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .unwrap();
    };
    rename("runtime_sessions", "set_aside");
    let sent = message(&new_id(), &FX.prompts.greeting);
    host.send_message(&sent);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert!(failure.error.contains("reading a chat"), "{failure}");
    assert_eq!(host.came_back(), [""; 0]);
    assert_eq!(saved_line(&fixture.dir), [saved(&sent, false)]);
    assert!(fixture.fakes.pi.prompted().is_empty());
    drop(host);

    rename("set_aside", "runtime_sessions");
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.echoes_next(&sent).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// Whichever write fails, the line shown is the one the rows make, and so is the next start's.
#[tokio::test]
async fn after_a_failed_store_write_the_line_is_the_last_committed_rows() {
    for write in [Write::Insert, Write::Update, Write::Delete] {
        let (fixture, mut host, chat) = working(Opts::default()).await;
        let kept = message(&chat, &FX.prompts.probe);
        host.send_message(&kept);
        host.wait_line(&[&kept]).await;
        let db = store_file(&fixture, StartPart::ChatStore);
        let fault = WriteFault::on(&db, "waiting_prompts", &[write]);
        host.send(match write {
            Write::Insert => Command::SendPrompt(message(&chat, &FX.prompts.story)),
            Write::Delete => Command::WithdrawWaiting {
                message_id: kept.message_id.clone(),
            },
            _ => Command::CancelTurn,
        });
        host.failure().await;
        let rows = saved_line(&fixture.dir);
        let waiting: Vec<_> = (rows.iter()).filter(|(_, in_a_turn)| !in_a_turn).collect();
        assert_eq!(waiting, [&saved(&kept, false)], "{write:?}");
        assert_eq!(host.snap().waiting, std::slice::from_ref(&kept));
        drop((fault, host));

        let host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
        let restored = host.snap().waiting;
        let texts: Vec<_> = restored.iter().map(|prompt| &prompt.text).collect();
        assert_eq!(texts, rows.iter().map(|(text, _)| text).collect::<Vec<_>>());
    }
}

/// The task in hand and the message in line are saved: the next start has both.
#[tokio::test]
async fn only_text_evy_never_saved_comes_back_as_a_draft() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let waits = message(&chat, &FX.prompts.probe);
    host.send_message(&waits);
    host.wait_line(&[&waits]).await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let fault = WriteFault::on(&db, "waiting_prompts", &[Write::Insert]);
    let unsaved = message(&chat, &FX.prompts.story);
    host.send_message(&unsaved);
    host.failure().await;
    assert_eq!(host.came_back(), [&unsaved.text]);
    drop((fault, host));

    let host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let waiting = host.snap().waiting;
    assert_eq!(waiting[0].text, FX.prompts.long);
    assert_eq!(waiting[1..], [waits]);
}

/// A Pi in the middle of a task, and a message I took back when it was on its way there. What the
/// agent does with it is `steering`, once it may answer.
async fn withdrawn_on_its_way(steering: FakeSteering) -> (HostFixture, Host, WaitingPrompt) {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.set_steering(steering);
    pi.hold_turns().unwrap();
    pi.hold_steers().unwrap();
    let opts = Opts {
        steer: reader("now").0,
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let sent = message(&chat, &FX.prompts.probe);
    host.send_message(&sent);
    waits::until("the message on its way", TIMING.timeout(), || {
        pi.holds_a_steer()
    })
    .await;
    host.send(Command::WithdrawWaiting {
        message_id: sent.message_id.clone(),
    });
    host.wait_line(&[]).await;
    let line = [(FX.prompts.long.clone(), true), saved(&sent, false)];
    assert_eq!(saved_line(&fixture.dir), line);
    (fixture, host, sent)
}

#[tokio::test]
async fn a_withdrawn_message_the_agent_took_stays_with_its_task_after_a_crash() {
    let (fixture, mut host, sent) = withdrawn_on_its_way(FakeSteering::Takes).await;
    let id = turn_id(&host);
    fixture.fakes.pi.release_steers().unwrap();
    host.wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    let line = [(FX.prompts.long.clone(), true), saved(&sent, true)];
    assert_eq!(saved_line(&fixture.dir), line);
    host.kill().await;
    drop(host);

    fixture.fakes.pi.release_turns().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting[1..], std::slice::from_ref(&sent)[..]);
    host.wait_started().await;
    assert_eq!(turn_id(&host), id);
    host.finish(&sent.conversation_id).await.ok();
    let turns = host.saved_turns(&sent.conversation_id);
    assert_eq!((turns.len(), &turns[0].steering[0].text), (1, &sent.text));
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_withdrawn_message_the_agent_refused_is_gone() {
    let (fixture, mut host, sent) = withdrawn_on_its_way(FakeSteering::Refuses).await;
    let pi = &fixture.fakes.pi;
    pi.release_steers().unwrap();
    waits::until("the row gone", TIMING.timeout(), || {
        saved_line(&fixture.dir) == [(FX.prompts.long.clone(), true)]
    })
    .await;
    pi.release_turns().unwrap();
    host.finish(&sent.conversation_id).await.ok();
    assert_eq!(saved_line(&fixture.dir), []);
    assert_eq!(pi.prompted().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

/// The agent dies before it answers for the message.
#[tokio::test]
async fn a_withdrawn_message_is_gone_when_its_task_pauses_without_an_answer() {
    let (fixture, mut host, sent) = withdrawn_on_its_way(FakeSteering::Takes).await;
    let pi = &fixture.fakes.pi;
    kill(pi.agent_pid().unwrap());
    host.paused(&sent.conversation_id).await;
    let task = saved_line(&fixture.dir);
    assert!(matches!(task.as_slice(), [(_, true)]), "{task:?}");
    host.goes_on(&sent.conversation_id).await;
    assert_eq!(saved_line(&fixture.dir), task);
    wait_until("the agent has the prompt", || pi.prompted().len() >= 2).await;
    assert_eq!(pi.prompted().len(), 2);
    assert!(host.stop(&sent.conversation_id).await.cancelled);
    host.shutdown().await;
    fixture.assert_intact();
}

/// I quit, and the agent never answers for the message.
#[tokio::test]
async fn a_withdrawn_message_is_gone_after_i_quit_without_an_answer() {
    let (fixture, mut host, _) = withdrawn_on_its_way(FakeSteering::Takes).await;
    host.send(Command::Shutdown);
    host.wait_logged("shutdown requested").await;
    let settings = evy_host::config::Settings::defaults();
    host.clock.advance(settings.engine().shutdown_turn_wait);
    host.wait_done().await;
    assert_eq!(saved_line(&fixture.dir), []);
    fixture.assert_intact();
}
