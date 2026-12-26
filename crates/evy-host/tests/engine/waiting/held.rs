//! Send is taken whenever EVY can save the message: what holds one back, what is refused, and what
//! never enters the line.

use evy_contracts::parts::PartHealth;
use evy_host::api::{SwitchStep, TurnStage};

use super::*;
use crate::tools::{Computer, NEW};
use crate::turns::message_limit;

#[tokio::test]
async fn a_message_sent_while_evy_gets_ready_waits_and_is_sent_when_ready() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_check().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let sent = message(&new_id(), &FX.prompts.greeting);
    let blocked = host.held(&sent).await;
    assert!(
        matches!(blocked, Blocked::GettingReady { .. }),
        "{blocked:?}"
    );
    assert_eq!(saved_line(&fixture.dir), [saved(&sent, false)]);
    assert!(pi.prompted().is_empty());

    pi.release_check().unwrap();
    host.echoes_next(&sent).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// Each on a host of its own, with nothing running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_during_an_update_a_switch_or_a_rollback_waits() {
    let sent = message(&new_id(), &FX.prompts.greeting);

    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    adapter.publish(NEW);
    let updated = adapter.hold_updates();
    let mut host = computer.start().await;
    host.first_check();
    host.wait_snap("updating", |s| {
        matches!(s.blocked, Some(Blocked::Updating { .. }))
    })
    .await;
    let tool = "Pi's ACP adapter".to_owned();
    assert_eq!(host.held(&sent).await, Blocked::Updating { tool });
    updated.notify_one();
    host.echoes_next(&sent).await;
    host.shutdown().await;

    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let stopped = fixture.fakes.pi.hold_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let to = RuntimeKind::Hermes;
    host.wait_snap("switching", |s| {
        s.blocked == Some(Blocked::Switching { to })
    })
    .await;
    assert_eq!(host.held(&sent).await, Blocked::Switching { to });
    stopped.notify_one();
    assert_eq!(host.echoes_next(&sent).await.runtime, to);
    host.shutdown().await;

    let fixture = HostFixture::new();
    let hermes = &fixture.fakes.hermes;
    let mut host = fixture.ready().await;
    hermes.fail_next_starts(1);
    let stopped = hermes.hold_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("going back", |s| {
        (s.switch.as_ref()).is_some_and(|switch| switch.step == SwitchStep::RollBack)
    })
    .await;
    let to = RuntimeKind::Pi;
    assert_eq!(host.held(&sent).await, Blocked::SwitchingBack { to });
    stopped.notify_one();
    assert_eq!(host.echoes_next(&sent).await.runtime, to);
    assert!(hermes.prompted().is_empty());
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_to_a_failed_agent_waits() {
    let fixture = HostFixture::new();
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(Duration::ZERO);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    fixture.fakes.pi.fail_next_starts(backoff.attempts);
    let chat = host.begin(None, &FAKE.keywords.crash).await;
    host.wait_snap("Pi failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    let sent = message(&new_id(), &FX.prompts.greeting);
    let Blocked::Failed { parts } = host.held(&sent).await else {
        panic!("{:?}", host.snap().blocked)
    };
    assert_eq!(parts[0].id, PartId::Pi);
    assert!(matches!(parts[0].health, PartHealth::Failed { .. }));
    assert_eq!(host.came_back(), [""; 0]);

    host.send(Command::RestartRuntime);
    host.finish(&chat).await.ok();
    host.echoes_next(&sent).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_task_in_hand_is_outside_the_limit_of_twenty() {
    let twenty = evy_host::config::Settings::defaults()
        .engine()
        .limits
        .max_waiting;
    assert_eq!(twenty, 20);
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let sent: Vec<_> = (0..twenty)
        .map(|n| message(&chat, &format!("{} {n}", FX.prompts.probe)))
        .collect();
    for prompt in &sent {
        host.send_message(prompt);
    }
    host.wait_line(&sent.iter().collect::<Vec<_>>()).await;
    host.kill().await;
    drop(host);

    // The task that was cut off is in the line again, and still outside the limit.
    let pi = &fixture.fakes.pi;
    pi.hold_check().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting.len(), twenty + 1);
    let last = &sent[twenty - 1];
    host.send(Command::WithdrawWaiting {
        message_id: last.message_id.clone(),
    });
    let place = message(&chat, &FX.prompts.story);
    host.send_message(&place);
    let refused = message(&chat, &FX.prompts.greeting);
    host.send_message(&refused);
    host.wait_event(|e| matches!(e, Event::PromptRefused { .. }))
        .await;
    assert_eq!(host.came_back(), [&refused.text]);
    let snap = host.snap();
    assert_eq!(snap.waiting.len(), twenty + 1);
    assert_eq!(snap.waiting.last(), Some(&place));
    host.shutdown().await;
    fixture.assert_intact();
}

/// The limit is on the bytes of my own text, and counts nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_over_the_size_limit_is_refused_with_its_text() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let text = format!("{}a", "é".repeat(message_limit() / "é".len()));
    assert_eq!(text.len(), message_limit() + 1);
    let long = message(&new_id(), &text);
    host.send_message(&long);
    let event = host
        .wait_event(|e| matches!(e, Event::PromptRefused { .. }))
        .await;
    let refused = Event::PromptRefused {
        message_id: long.message_id,
        conversation_id: long.conversation_id,
        text,
        reason: PromptRefusal::TooLong {
            limit: message_limit(),
        },
    };
    assert_eq!(event, refused);
    assert_eq!(saved_line(&fixture.dir), []);
    assert_eq!(fixture.fakes.pi.prompted(), Vec::<String>::new());
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_scheduled_task_stays_out_of_the_waiting_line() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    scheduled_turn(&mut host).await;
    let snap = host.snap();
    assert!(snap.active_turn.unwrap().scheduled);
    assert_eq!(snap.waiting, []);
    assert_eq!(saved_line(&fixture.dir), []);
    host.kill().await;
    drop(host);

    let host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, []);
}

/// My message waits, is in a task whose chat opens, and is with the agent.
#[tokio::test]
async fn the_snapshot_tells_waiting_from_sent() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    let stage = |s: &HostSnapshot| s.active_turn.as_ref().map(|turn| turn.stage);
    assert_eq!(stage(&host.snap()), Some(TurnStage::Sent));
    let next = message(&new_id(), &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    assert_eq!(pi.prompted().len(), 1);

    pi.hold_sessions().unwrap();
    assert!(host.stop(&chat).await.cancelled);
    host.wait_started().await;
    let snap = host.wait_line(&[]).await;
    assert_eq!(stage(&snap), Some(TurnStage::Preparing));
    assert_eq!(pi.prompted().len(), 1);

    pi.release_sessions().unwrap();
    host.wait_snap("sent", |s| stage(s) == Some(TurnStage::Sent))
        .await;
    waits::until("the prompt", TIMING.timeout(), || pi.prompted().len() == 2).await;
    host.shutdown().await;
    fixture.assert_intact();
}
