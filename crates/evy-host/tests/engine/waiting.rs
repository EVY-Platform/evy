//! Messages sent while a turn runs: they wait in line and run in order, one at a time.

use evy_host::api::{PromptRefusal, WaitingPrompt};

use super::steer::reader;
use super::*;

#[path = "waiting/crash.rs"]
mod crash;
#[path = "waiting/held.rs"]
mod held;

pub(super) fn message(conversation_id: &str, text: &str) -> WaitingPrompt {
    WaitingPrompt::new(Some(conversation_id.to_owned()), text.to_owned())
}

/// The text of each message the host in `dir` saved, in line order, and whether a turn has it.
pub(super) fn saved_line(dir: &Path) -> Vec<(String, bool)> {
    let db = rusqlite::Connection::open(DataLayout::new(dir).db()).unwrap();
    let mut query = db
        .prepare("SELECT text, turn_id IS NOT NULL FROM waiting_prompts ORDER BY position")
        .unwrap();
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
    rows.unwrap().map(Result::unwrap).collect()
}

fn saved(message: &WaitingPrompt, in_a_turn: bool) -> (String, bool) {
    (message.text.clone(), in_a_turn)
}

impl Host {
    pub(super) fn send_message(&self, message: &WaitingPrompt) {
        self.send(Command::SendPrompt(message.clone()));
    }

    /// Waits until exactly `messages` are in line, in this order.
    pub(super) async fn wait_line(&mut self, messages: &[&WaitingPrompt]) -> HostSnapshot {
        self.wait_snap(&format!("the line {messages:?}"), |s| {
            s.waiting.iter().eq(messages.iter().copied())
        })
        .await
    }

    /// Sends `message`, which joins the end of the line: what holds the work back then, if not only a task.
    async fn joins(&mut self, message: &WaitingPrompt) -> Option<Blocked> {
        self.send_message(message);
        let snap = self
            .wait_snap("the message waits", |s| s.waiting.last() == Some(message))
            .await;
        snap.blocked
    }

    /// Sends `message`, which joins the end of the line because something holds it back: what that is.
    pub(super) async fn held(&mut self, message: &WaitingPrompt) -> Blocked {
        let blocked = self.joins(message).await;
        blocked.expect("something holds the message back")
    }

    /// [`Self::held`], for a message I then take back.
    pub(super) async fn held_then_withdrawn(&mut self) -> Blocked {
        let blocked = self.joins_then_withdrawn().await;
        blocked.expect("something holds the message back")
    }

    /// [`Self::joins`], for a message I then take back.
    pub(super) async fn joins_then_withdrawn(&mut self) -> Option<Blocked> {
        let message = message(&new_id(), &FX.prompts.greeting);
        let blocked = self.joins(&message).await;
        self.send(Command::WithdrawWaiting {
            message_id: message.message_id.clone(),
        });
        self.wait_snap("the message is taken back", |s| {
            !s.waiting.contains(&message)
        })
        .await;
        blocked
    }

    /// The text of each message that came back to me.
    pub(super) fn came_back(&self) -> Vec<&str> {
        let back = self.seen.iter().filter_map(|event| match event {
            Event::PromptRefused { text, .. } => Some(text.as_str()),
            _ => None,
        });
        back.collect()
    }

    /// Runs `message`, which starts next, to its end.
    pub(super) async fn run_next(&mut self, message: &WaitingPrompt) -> TurnReply {
        self.wait_started().await;
        let Event::TurnStarted {
            conversation_id,
            message_id,
            user_text,
            ..
        } = &self.seen[self.started_at]
        else {
            unreachable!()
        };
        assert_eq!(
            (conversation_id, message_id.as_ref(), user_text),
            (
                &message.conversation_id,
                Some(&message.message_id),
                &message.text
            )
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
pub(super) async fn working(opts: Opts) -> (HostFixture, Host, String) {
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
            reason: PromptRefusal::LineFull { limit: 1 },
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

/// A task the agent failed, and one the agent died in, which goes on in its next launch. The line waits
/// for both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_task_does_not_drop_the_line() {
    let backoff = &FX.restart_backoff;
    for (failing, fails) in [(&FAKE.keywords.fail, true), (&FAKE.keywords.crash, false)] {
        let fixture = HostFixture::new();
        let pi = &fixture.fakes.pi;
        let opts = backoff.opts(backoff.delay);
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        // The task fails only once its session opens, when the message is in line.
        pi.hold_sessions().unwrap();
        let chat = host.begin(None, failing).await;
        let next = message(&chat, &FX.prompts.probe);
        host.send_message(&next);
        host.wait_line(&[&next]).await;
        pi.release_sessions().unwrap();

        let ended = host.finish(&chat).await;
        assert_eq!(ended.error.is_some(), fails, "{ended:?}");
        assert!(!ended.cancelled, "{ended:?}");
        host.echoes_next(&next).await;
        assert_eq!(pi.starts(), 2, "{failing}");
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

#[tokio::test]
async fn waiting_messages_survive_a_restart() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let first = message(&chat, &FX.prompts.probe);
    let withdrawn = message(&chat, &FX.prompts.story);
    let second = message(&new_id(), &FX.prompts.greeting);
    for message in [&first, &withdrawn, &second] {
        host.send_message(message);
    }
    host.send(Command::WithdrawWaiting {
        message_id: withdrawn.message_id.clone(),
    });
    host.wait_line(&[&first, &second]).await;
    host.shutdown().await;
    drop(host);

    fixture.fakes.pi.release_turns().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, [first.clone(), second.clone()]);
    host.echoes_next(&first).await;
    host.echoes_next(&second).await;
    host.shutdown().await;
    assert_eq!(saved_line(&fixture.dir), []);
    fixture.assert_intact();
}

/// The agent had finished the reply, and the host died before it saved it.
#[tokio::test]
async fn a_message_handed_to_a_task_that_never_saved_waits_again_after_a_crash() {
    let hooks = EngineHooks::default();
    let (fixture, mut host, chat) = working(Opts {
        hooks: hooks.clone(),
        ..Opts::default()
    })
    .await;
    let handed = message(&chat, &FX.prompts.probe);
    let next = message(&chat, &FX.prompts.greeting);
    host.send_message(&handed);
    host.send_message(&next);
    host.wait_line(&[&handed, &next]).await;
    assert!(host.stop(&chat).await.cancelled);
    host.wait_started().await;
    host.wait_line(&[&next]).await;
    let line = [saved(&handed, true), saved(&next, false)];
    assert_eq!(saved_line(&fixture.dir), line);
    hooks.die_before_commit.store(true, Ordering::SeqCst);
    fixture.fakes.pi.release_turns().unwrap();
    host.wait_done().await;
    assert!(host.turn_ids(&chat).is_empty());
    drop(host);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, [handed.clone(), next.clone()]);
    host.echoes_next(&handed).await;
    host.echoes_next(&next).await;
    assert_eq!(host.turn_ids(&chat).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Its row is there while the task runs and gone once I am told how it ended, so a crash right
/// after does not run it again. The same goes for a task I stopped.
#[tokio::test]
async fn a_waiting_row_is_removed_after_the_turn_is_saved() {
    for stopped in [false, true] {
        let (fixture, mut host, chat) = working(Opts::default()).await;
        let next = message(&chat, &FX.prompts.probe);
        host.send_message(&next);
        host.wait_line(&[&next]).await;
        assert!(host.stop(&chat).await.cancelled);
        host.wait_started().await;
        host.wait_line(&[]).await;
        assert_eq!(saved_line(&fixture.dir), [saved(&next, true)]);
        if stopped {
            assert!(host.stop(&chat).await.cancelled);
        } else {
            fixture.fakes.pi.release_turns().unwrap();
            host.finish(&chat).await.ok();
        }
        assert_eq!(saved_line(&fixture.dir), []);
        host.kill().await;
        drop(host);

        let mut host = fixture.ready().await;
        assert_eq!(host.snap().waiting, []);
        assert_eq!(host.turn_ids(&chat).len(), usize::from(!stopped));
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// Both messages are in the chat of the first, and the reader takes everything it is asked about
/// for a correction. The one I send after the restart shows that it is asked.
#[tokio::test]
async fn a_restored_message_is_never_steered() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let first = message(&chat, &FX.prompts.probe);
    let restored = message(&chat, &FX.prompts.greeting);
    host.send_message(&first);
    host.send_message(&restored);
    host.wait_line(&[&first, &restored]).await;
    host.shutdown().await;
    drop(host);

    let pi = &fixture.fakes.pi;
    let (steer, asked) = reader("now");
    let opts = Opts {
        steer,
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    host.wait_started().await;
    host.wait_chunk(&chat).await;
    let typed = message(&chat, &FX.prompts.story);
    host.send_message(&typed);
    host.wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    host.wait_line(&[&restored]).await;
    let question = (first.text.clone(), typed.text.clone());
    assert_eq!(*asked.lock().unwrap(), [question]);
    assert_eq!(pi.steered().unwrap(), [typed.text]);

    pi.release_turns().unwrap();
    host.finish(&chat).await.ok();
    host.echoes_next(&restored).await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_message_that_cannot_be_saved_comes_back() {
    let (fixture, mut host, chat) = working(Opts::default()).await;
    let db = DataLayout::new(&fixture.dir).db();
    let fault = WriteFault::on(&db, "waiting_prompts", &[Write::Insert]);
    let unsaved = message(&chat, &FX.prompts.probe);
    host.send_message(&unsaved);
    let event = host
        .wait_event(|e| matches!(e, Event::PromptRefused { .. }))
        .await;
    let refused = Event::PromptRefused {
        message_id: unsaved.message_id,
        conversation_id: unsaved.conversation_id,
        text: unsaved.text,
        reason: PromptRefusal::NotSaved,
    };
    assert_eq!(event, refused);
    assert_eq!(host.snap().waiting, []);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    drop(fault);
    fixture.assert_intact();
}

/// Going on would run a message twice, or one I took back: the host stops, and the next start has
/// the line as it was saved.
#[tokio::test]
async fn a_waiting_line_that_cannot_be_saved_shows_the_start_screen() {
    for write in [Write::Update, Write::Delete] {
        let (fixture, mut host, chat) = working(Opts::default()).await;
        let next = message(&chat, &FX.prompts.probe);
        host.send_message(&next);
        host.wait_line(&[&next]).await;
        let db = DataLayout::new(&fixture.dir).db();
        let fault = WriteFault::on(&db, "waiting_prompts", &[write]);
        host.send(match write {
            Write::Delete => Command::WithdrawWaiting {
                message_id: next.message_id.clone(),
            },
            _ => Command::CancelTurn,
        });
        let failure = host.failure().await;
        assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
        assert!(failure.error.contains(faults::MESSAGE), "{failure}");
        assert_eq!(fixture.fakes.pi.prompted().len(), 1, "{write:?}");
        drop((fault, host));

        fixture.fakes.pi.release_turns().unwrap();
        let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
        let mut waiting = host.snap().waiting;
        assert_eq!(waiting.pop().as_ref(), Some(&next));
        // I stopped the task in one case. In the other it was cut off, and starts again first.
        for task in waiting {
            assert!(matches!(write, Write::Delete), "{task:?}");
            assert_eq!(task.text, FX.prompts.long);
            host.echoes_next(&task).await;
        }
        host.echoes_next(&next).await;
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// Nothing of a turn that cannot be saved is kept but my message, which the next start runs: one that
/// waited for its turn like one that did not. Nothing comes back to me.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_cannot_be_saved_stops_evy() {
    for waited in [false, true] {
        let (fixture, mut host, chat) = working(Opts::default()).await;
        let next = message(&chat, &FX.prompts.long);
        if waited {
            host.send_message(&next);
            host.wait_line(&[&next]).await;
            assert!(host.stop(&chat).await.cancelled);
            host.wait_started().await;
        }
        let db = store_file(&fixture, StartPart::ChatStore);
        let fault = WriteFault::on(&db, "turns", &[Write::Insert]);
        fixture.fakes.pi.release_turns().unwrap();
        let failure = host.failure().await;
        assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
        assert!(failure.error.contains(faults::MESSAGE), "{failure}");
        assert_eq!(host.came_back(), [""; 0]);
        assert!(host.turn_ids(&chat).is_empty());
        drop((fault, host));

        let host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
        let waiting = host.snap().waiting;
        let texts: Vec<_> = waiting.iter().map(|prompt| &prompt.text).collect();
        assert_eq!(texts, [&FX.prompts.long]);
        // The one I stopped said the same, and is not the one that comes back.
        assert_eq!(waiting.contains(&next), waited);
    }
}
