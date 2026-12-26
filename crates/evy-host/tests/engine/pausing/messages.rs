//! Messages about a paused task: they steer it once it carries on, and any other waits behind it.

use evy_host::runtime::fake::FakeOpen;

use super::*;
use crate::steer::{OTHER, held_reader, next_question, reader};

/// A host with a paused task, where `steer` reads my messages.
async fn paused_with(steer: Option<SteerScript>, opts: Opts) -> (HostFixture, Model, Host, String) {
    let (fixture, model, mut host) = breakable(Opts { steer, ..opts }).await;
    fixture.fakes.hermes.hold_turns().unwrap();
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    host.break_for(&model, &chat).await;
    (fixture, model, host, chat)
}

impl Host {
    /// The running turn takes `messages`, in this order.
    async fn takes(&mut self, messages: &[&WaitingPrompt]) {
        for expected in messages {
            let event = self
                .wait_event(|e| matches!(e, Event::PromptSteered { .. }))
                .await;
            let Event::PromptSteered { message_id, .. } = event else {
                unreachable!()
            };
            assert_eq!(message_id, expected.message_id);
        }
    }
}

#[tokio::test]
async fn messages_about_a_paused_task_steer_it_in_order_once_it_carries_on() {
    let (steer, asked) = reader("now");
    let (fixture, model, mut host, chat) = Box::pin(paused_with(steer, Opts::default())).await;
    let pi = &fixture.fakes.pi;
    let first = message(&chat, &FX.prompts.probe);
    let withdrawn = message(&chat, &FX.prompts.story);
    let other = message(&chat, OTHER);
    let second = message(&chat, &FX.prompts.greeting);
    for sent in [&first, &withdrawn, &other, &second] {
        host.send_message(sent);
    }
    host.wait_line(&[&first, &withdrawn, &other, &second]).await;
    host.send(Command::WithdrawWaiting {
        message_id: withdrawn.message_id,
    });
    host.wait_line(&[&first, &other, &second]).await;
    assert_eq!(asked.lock().unwrap().len(), 0, "read during the pause");
    model.works();
    host.takes(&[&first, &second]).await;
    assert_eq!(pi.steered().unwrap(), [&*first.text, &*second.text]);
    host.wait_line(&[&other]).await;

    pi.release_turns().unwrap();
    assert!(host.finish(&chat).await.turn_id.is_some());
    host.echoes_next(&other).await;
    let saved = host.saved_turns(&chat);
    let steering = saved[0].steering.iter().map(|m| &m.text);
    assert!(steering.eq([&first.text, &second.text]));
    host.shutdown().await;
    fixture.assert_intact();
}

/// It was still being read when the part broke, and the answer is for a launch that is gone.
#[tokio::test]
async fn a_message_sent_just_before_the_pause_steers_the_task_before_those_sent_in_it() {
    let (steer, mut questions) = held_reader();
    let (fixture, model, mut host) = breakable(Opts {
        steer,
        ..Opts::default()
    })
    .await;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    let before = message(&chat, &FX.prompts.probe);
    host.send_message(&before);
    let (_, mut unread) = next_question(&mut questions).await;
    host.break_for(&model, &chat).await;
    timeout(TIMING.timeout(), unread.closed())
        .await
        .expect("still read during the pause");
    let during = message(&chat, &FX.prompts.greeting);
    host.send_message(&during);
    host.wait_line(&[&before, &during]).await;
    model.works();
    for _ in 0..2 {
        let (_, answer) = next_question(&mut questions).await;
        answer.send("now".to_owned()).unwrap();
    }
    host.takes(&[&before, &during]).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    fixture.assert_intact();
}

/// The agent's own chat does not load, and the task starts again from my message.
#[tokio::test]
async fn a_message_sent_during_a_pause_steers_a_task_that_starts_again() {
    let (fixture, model, mut host, chat) =
        Box::pin(paused_with(reader("now").0, Opts::default())).await;
    let pi = &fixture.fakes.pi;
    let sent = message(&chat, &FX.prompts.probe);
    host.send_message(&sent);
    host.wait_line(&[&sent]).await;
    host.wait_snap("the new launch runs", |s| s.runtime.agent.is_some())
        .await;
    pi.script_opens(&[FakeOpen::Refuse]).unwrap();
    model.works();
    host.takes(&[&sent]).await;
    let said = host.said_in(&chat).await;
    assert_eq!(said.last(), Some(&REPAIR_TEXT.paused.again));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_message_about_a_paused_task_waits_behind_it_when_the_agent_cannot_be_steered() {
    let (steer, asked) = reader("now");
    let opts = Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..Opts::default()
    };
    let (fixture, model, mut host, chat) = Box::pin(paused_with(steer, opts)).await;
    let hermes = &fixture.fakes.hermes;
    let next = message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    hermes.release_turns().unwrap();
    model.works();
    assert!(host.finish(&chat).await.turn_id.is_some());
    host.echoes_next(&next).await;
    assert_eq!(hermes.steered().unwrap(), [""; 0]);
    assert_eq!(asked.lock().unwrap().len(), 0);
    host.shutdown().await;
    fixture.assert_intact();
}
