//! Messages sent while a turn runs: they wait in line and run in order, one at a time.

use evy_host::api::{PromptRefusal, WaitingPrompt};

use super::*;

pub(super) fn message(conversation_id: &str, text: &str) -> WaitingPrompt {
    WaitingPrompt {
        message_id: new_id(),
        conversation_id: conversation_id.to_owned(),
        text: text.to_owned(),
    }
}

impl Host {
    pub(super) fn send_message(&self, message: &WaitingPrompt) {
        self.send(Command::SendPrompt {
            message_id: message.message_id.clone(),
            conversation_id: message.conversation_id.clone(),
            text: message.text.clone(),
        });
    }

    /// Waits until exactly `messages` are in line, in this order.
    pub(super) async fn wait_line(&mut self, messages: &[&WaitingPrompt]) -> HostSnapshot {
        self.wait_snap(&format!("the line {messages:?}"), |s| {
            s.waiting.iter().eq(messages.iter().copied())
        })
        .await
    }

    /// Runs `message`, which starts next, to its end.
    pub(super) async fn run_next(&mut self, message: &WaitingPrompt) -> TurnReply {
        self.wait_started().await;
        let Event::TurnStarted {
            conversation_id,
            user_text,
            scheduled,
            ..
        } = &self.seen[self.started_at]
        else {
            unreachable!()
        };
        assert_eq!(
            (conversation_id, user_text, scheduled),
            (&message.conversation_id, &message.text, &false)
        );
        self.finish(&message.conversation_id).await
    }

    /// [`Self::run_next`], for a message the agent echoes.
    pub(super) async fn echoes_next(&mut self, message: &WaitingPrompt) -> TurnReply {
        let reply = self.run_next(message).await;
        assert_eq!(reply.ok(), FAKE.replies.echo(&message.text));
        reply
    }
}

/// A host whose Pi is held at the end of a reply, and that reply's chat.
async fn working(opts: Opts) -> (HostFixture, Host, String) {
    let (fixture, mut host) = approval_host(opts).await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    (fixture, host, chat)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_during_a_task_waits_and_runs_next() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let next = message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    let snap = host.wait_line(&[&next]).await;
    assert_eq!(snap.active_turn.unwrap().user_text, FX.prompts.long);

    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.echoes_next(&next).await;
    assert!(host.snap().waiting.is_empty());
    let saved = host.saved_turns(&chat);
    let texts: Vec<_> = saved.iter().map(|turn| &turn.user_text).collect();
    assert_eq!(texts, [&FX.prompts.long, &next.text]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_messages_keep_their_order() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let first = message(&chat, &FX.prompts.probe);
    let second = message(&new_id(), &FX.prompts.greeting);
    let third = message(&chat, &FX.prompts.story);
    for message in [&first, &second, &third] {
        host.send_message(message);
    }
    host.wait_line(&[&first, &second, &third]).await;

    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    for message in [&first, &second, &third] {
        host.echoes_next(message).await;
    }
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_message_can_be_withdrawn() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let withdrawn = message(&chat, &FX.prompts.probe);
    let kept = message(&chat, &FX.prompts.greeting);
    host.send_message(&withdrawn);
    host.send_message(&kept);
    host.wait_line(&[&withdrawn, &kept]).await;
    // The second one finds it gone, and takes nothing else out.
    for _ in 0..2 {
        host.send(Command::WithdrawWaiting {
            message_id: withdrawn.message_id.clone(),
        });
    }
    host.wait_logged("message not withdrawn").await;
    host.wait_line(&[&kept]).await;

    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.echoes_next(&kept).await;
    assert_eq!(host.turn_ids(&chat).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_over_the_limit_is_refused_with_its_text() {
    let (fixture, mut host, chat) = working(Opts::tuned(|o| o.limits.engine.max_waiting = 1)).await;
    let waiting = message(&chat, &FX.prompts.probe);
    let refused = message(&new_id(), &FX.prompts.greeting);
    host.send_message(&waiting);
    host.send_message(&refused);
    let event = host
        .wait_event(|e| matches!(e, Event::PromptRefused { .. }))
        .await;
    assert_eq!(
        event,
        Event::PromptRefused {
            message_id: refused.message_id.clone(),
            conversation_id: refused.conversation_id.clone(),
            text: refused.text.clone(),
            reason: PromptRefusal::LineFull,
        }
    );
    host.wait_line(&[&waiting]).await;

    // A place that comes free is taken again.
    host.send(Command::WithdrawWaiting {
        message_id: waiting.message_id.clone(),
    });
    host.send_message(&refused);
    host.wait_line(&[&refused]).await;
    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.echoes_next(&refused).await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_ends_the_task_and_the_next_message_starts() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let first = message(&chat, &FX.prompts.probe);
    let second = message(&chat, &FX.prompts.greeting);
    host.send_message(&first);
    host.send_message(&second);
    host.wait_line(&[&first, &second]).await;

    assert!(host.stop(&chat).await.cancelled);
    host.wait_started().await;
    // The one Stop ended one task: the second message still waits for the first.
    let snap = host.wait_line(&[&second]).await;
    let active = snap.active_turn.unwrap();
    assert_eq!(active.user_text, first.text);
    assert!(!active.cancelling);
    fixture.fakes.pi.release_turns().unwrap();
    assert_eq!(
        host.finish(&chat).await.ok(),
        FAKE.replies.echo(&first.text)
    );
    host.echoes_next(&second).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// A task the agent failed, and one the agent died in: then the line waits for the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_task_does_not_drop_the_line() {
    let backoff = &FX.restart_backoff;
    for (failing, starts) in [(&FAKE.keywords.fail, 1), (&FAKE.keywords.crash, 2)] {
        let fixture = HostFixture::new();
        let pi = &fixture.fakes.pi;
        let opts = Opts {
            hooks: backoff.hooks(backoff.delay),
            ..Opts::default()
        };
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        // The task fails only once its session opens, when the message is in line.
        pi.hold_sessions().unwrap();
        let chat = host.begin(None, failing).await;
        let next = message(&chat, &FX.prompts.probe);
        host.send_message(&next);
        host.wait_line(&[&next]).await;
        pi.release_sessions().unwrap();

        let failed = host.finish(&chat).await;
        assert!(failed.error.is_some() && !failed.cancelled, "{failed:?}");
        host.echoes_next(&next).await;
        assert_eq!(pi.starts(), starts, "{failing}");
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// The scheduled run came due first, but its prompt has not reached the agent: it makes way for
/// my message and runs after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_messages_go_before_a_due_schedule() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = fixture.ready().await;
    pi.hold_sessions().unwrap();
    let now = now_ms();
    let due_in = FX.scheduling.scheduled_tool_due_in_ms;
    let schedule = schedule_for(&host, Frequency::Once, now, now + due_in);
    host.pass_ms(due_in);
    host.wait_snap("the scheduled run is being prepared", |s| {
        s.active_turn.as_ref().is_some_and(|turn| turn.scheduled)
    })
    .await;
    let mine = message(&new_id(), &FX.prompts.probe);
    host.send_message(&mine);
    host.wait_line(&[&mine]).await;

    pi.release_sessions().unwrap();
    host.echoes_next(&mine).await;
    wait_until("the scheduled run is saved", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_line_carries_on_after_a_switch() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let next = message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;

    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    let reply = host.echoes_next(&next).await;
    assert_eq!(reply.runtime, RuntimeKind::Hermes);
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_messages_waiting_in_a_new_chat_share_one_chat() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let new_chat = new_id();
    let first = message(&new_chat, &FX.recall.code.plant);
    let second = message(&new_chat, &FX.recall.code.ask);
    host.send_message(&first);
    host.send_message(&second);
    host.wait_line(&[&first, &second]).await;

    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.run_next(&first).await.ok();
    // The second message is answered from the first one's chat.
    let reply = host.run_next(&second).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert_eq!(host.turn_ids(&new_chat).len(), 2);
    assert_eq!(host.store.conversations().unwrap().len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_second_prompt_reaches_a_working_agent() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    let same_chat = message(&chat, &FX.prompts.probe);
    let other_chat = message(&new_id(), &FX.prompts.greeting);
    host.send_message(&same_chat);
    host.send_message(&other_chat);
    host.wait_line(&[&same_chat, &other_chat]).await;
    waits::never("a second prompt reaches the agent", || {
        pi.prompted().len() != 1
    })
    .await;

    pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.echoes_next(&same_chat).await;
    host.echoes_next(&other_chat).await;
    assert_eq!(pi.prompted().len(), 3);
    host.shutdown().await;
    fixture.assert_intact();
}
