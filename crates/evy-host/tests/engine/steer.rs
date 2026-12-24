//! Messages about the task in hand: they join the running turn, by both forms of steering (Pi's
//! method and Hermes' command), and everything else waits.

use evy_contracts::HERMES_SESSION;
use evy_contracts::record::{SteeringMessage, said};
use evy_host::api::{ChunkKind, WaitingPrompt};
use evy_host::runtime::fake::FakeSteering;

use super::waiting::{message, saved_line};
use super::*;

const TASK: &str = "paint the fence red";
const CORRECTION: &str = "use the blue one instead";
const DETAIL: &str = "and the gate too";
const OTHER: &str = "what's the weather tomorrow";

/// What the reader was asked: the task's message and the new one.
pub(super) type Asked = Arc<Mutex<Vec<(String, String)>>>;

/// A reader that says `about` for each message but [`OTHER`], which is for later.
pub(super) fn reader(about: &'static str) -> (Option<SteerScript>, Asked) {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let script: SteerScript = Arc::new(move |task: &str, message: &str| {
        (seen.lock().unwrap()).push((task.to_owned(), message.to_owned()));
        let word = if message == OTHER { "later" } else { about };
        Box::pin(std::future::ready(Some(word.to_owned())))
    });
    (Some(script), asked)
}

/// One question of [`held_reader`]: the new message, and where its answer goes.
type Question = (String, oneshot::Sender<String>);

/// A reader whose every answer the test gives.
fn held_reader() -> (Option<SteerScript>, mpsc::UnboundedReceiver<Question>) {
    let (started, questions) = mpsc::unbounded_channel();
    let script: SteerScript = Arc::new(move |_task: &str, message: &str| {
        let (reply, answer) = oneshot::channel();
        started.send((message.to_owned(), reply)).unwrap();
        Box::pin(async move { answer.await.ok() })
    });
    (Some(script), questions)
}

async fn next_question(questions: &mut mpsc::UnboundedReceiver<Question>) -> Question {
    (timeout(TIMING.timeout(), questions.recv()).await)
        .expect("the reader was asked in time")
        .expect("the engine is running")
}

fn answer(question: Question, about: &str) {
    question.1.send(about.to_owned()).unwrap();
}

/// A host whose `kind` steers as `steering` says and is held at the end of its reply to [`TASK`].
struct Working {
    fixture: HostFixture,
    host: Host,
    chat: String,
    kind: RuntimeKind,
}

impl Working {
    async fn start(kind: RuntimeKind, steering: FakeSteering, opts: Opts) -> Working {
        let fixture = HostFixture::new();
        let opts = Opts {
            runtime: Some(kind),
            ..opts
        };
        let fake = fake(&fixture, kind);
        fake.set_steering(steering);
        fake.hold_turns().unwrap();
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        let chat = host.begin(None, TASK).await;
        host.wait_chunk(&chat).await;
        Working {
            fixture,
            host,
            chat,
            kind,
        }
    }

    /// On Pi, with a reader that takes every message for one about the task.
    async fn steered(opts: Opts) -> Working {
        let steer = reader("now").0;
        let opts = Opts { steer, ..opts };
        Box::pin(Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts)).await
    }

    fn fake(&self) -> &FakeAdapter {
        fake(&self.fixture, self.kind)
    }

    fn send(&self, text: &str) -> WaitingPrompt {
        let sent = message(&self.chat, text);
        self.host.send_message(&sent);
        sent
    }

    /// Waits until the running turn took a message, and says which and what turn.
    async fn wait_steered(&mut self) -> (String, String) {
        let event = (self.host)
            .wait_event(|e| matches!(e, Event::PromptSteered { .. }))
            .await;
        let Event::PromptSteered {
            message_id,
            turn_id,
            ..
        } = event
        else {
            unreachable!()
        };
        (message_id, turn_id)
    }

    /// Sends `text` and waits until the running turn has it.
    async fn steer(&mut self, text: &str) {
        let sent = self.send(text);
        assert_eq!(self.wait_steered().await.0, sent.message_id);
    }

    /// Lets the task end well.
    async fn finish(&mut self) -> TurnReply {
        self.fake().release_turns().unwrap();
        let chat = self.chat.clone();
        let reply = self.host.finish(&chat).await;
        assert_eq!(reply.ok(), FAKE.replies.echo(TASK));
        reply
    }

    fn saved_texts(&self) -> Vec<String> {
        let saved = self.host.saved_turns(&self.chat);
        saved.into_iter().map(|turn| turn.user_text).collect()
    }

    fn starts_seen(&self) -> usize {
        self.started().len()
    }

    /// The text of each turn the app was told of.
    fn started(&self) -> Vec<&str> {
        let events = self.host.seen.iter();
        events
            .filter_map(|e| match e {
                Event::TurnStarted { user_text, .. } => Some(user_text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Ends the task while Hermes says nothing yet about the message it kept: EVY works, and the
    /// app has only the line.
    async fn finish_before_kept(&mut self, line: &[&WaitingPrompt]) {
        self.fake().hold_kept().unwrap();
        self.finish().await;
        self.host
            .wait_snap("the kept message has its turn", |s| {
                s.runtime.state == RuntimeState::Busy && s.active_turn.is_none()
            })
            .await;
        self.host.wait_line(line).await;
        assert_eq!(self.started(), [TASK]);
    }

    /// Every message is done with by now, so none runs again at the next start.
    async fn end(mut self) {
        self.host.shutdown().await;
        assert_eq!(saved_line(&self.fixture.dir), []);
        self.fixture.assert_intact();
    }
}

fn fake(fixture: &HostFixture, kind: RuntimeKind) -> &FakeAdapter {
    match kind {
        RuntimeKind::Pi => &fixture.fakes.pi,
        RuntimeKind::Hermes => &fixture.fakes.hermes,
    }
}

#[tokio::test]
async fn a_message_about_the_task_in_hand_steers_it() {
    for kind in RuntimeKind::ALL {
        let (steer, asked) = reader("now");
        let opts = Opts {
            steer,
            ..Opts::default()
        };
        let mut w = Working::start(kind, FakeSteering::Takes, opts).await;
        let sent = w.send(CORRECTION);
        let (message_id, turn_id) = w.wait_steered().await;
        assert_eq!(message_id, sent.message_id);
        w.host.wait_line(&[]).await;
        assert_eq!(w.fake().steered().unwrap(), [CORRECTION], "{kind}");
        // Only my own words are read.
        let question = (TASK.to_owned(), CORRECTION.to_owned());
        assert_eq!(*asked.lock().unwrap(), [question]);

        assert_eq!(w.finish().await.turn_id, Some(turn_id));
        w.end().await;
    }
}

/// The second message is read first, and still does not overtake the one before it.
#[tokio::test]
async fn a_steered_task_keeps_running_as_one_turn() {
    for kind in RuntimeKind::ALL {
        let (steer, mut questions) = held_reader();
        let opts = Opts {
            steer,
            ..Opts::default()
        };
        let mut w = Working::start(kind, FakeSteering::Takes, opts).await;
        let sent = [w.send(CORRECTION), w.send(DETAIL)];
        let first = next_question(&mut questions).await;
        let second = next_question(&mut questions).await;
        let (first, second) = if first.0 == CORRECTION {
            (first, second)
        } else {
            (second, first)
        };
        answer(second, "now");
        answer(first, "now");
        for message in &sent {
            assert_eq!(w.wait_steered().await.0, message.message_id, "{kind}");
        }
        assert_eq!(w.fake().steered().unwrap(), [CORRECTION, DETAIL]);
        w.finish().await;
        assert_eq!(w.fake().prompted().len(), 1, "{kind}: one prompt");
        assert_eq!(w.starts_seen(), 1, "{kind}: one turn");
        assert_eq!(w.saved_texts(), [TASK]);
        w.end().await;
    }
}

/// Whatever is not a clear "now" waits: the message after it steers, which shows that the first
/// one was read and passed over.
#[tokio::test]
async fn an_unsure_message_stays_queued() {
    for about in ["unsure", "later", "not a word of the contract"] {
        let (steer, mut questions) = held_reader();
        let opts = Opts {
            steer,
            ..Opts::default()
        };
        let mut w = Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts).await;
        let unsure = w.send(DETAIL);
        answer(next_question(&mut questions).await, about);
        let clear = w.send(CORRECTION);
        answer(next_question(&mut questions).await, "now");
        assert_eq!(w.wait_steered().await.0, clear.message_id);
        w.host.wait_line(&[&unsure]).await;
        assert_eq!(w.fake().steered().unwrap(), [CORRECTION], "{about}");

        w.finish().await;
        w.host.echoes_next(&unsure).await;
        w.end().await;
    }
}

#[tokio::test]
async fn a_slow_reader_leaves_the_message_queued() {
    let steer: SteerScript = Arc::new(|_, _| Box::pin(std::future::pending()));
    let opts = Opts {
        steer: Some(steer),
        ..Opts::tuned(|o| o.timing.steer.timeout = TIMING.poll())
    };
    let mut w = Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts).await;
    let sent = w.send(CORRECTION);
    w.host.wait_logged("is about (timeout)").await;
    w.host.wait_line(&[&sent]).await;
    w.finish().await;
    w.host.echoes_next(&sent).await;
    assert_eq!(w.fake().steered().unwrap(), [""; 0]);
    let told = |e: &Event| matches!(e, Event::Log(l) if l.message.contains(CORRECTION));
    assert!(!w.host.seen.iter().any(told), "my words are in the log");
    w.end().await;
}

#[tokio::test]
async fn a_reader_answer_for_a_finished_task_runs_the_message_next() {
    let (steer, mut questions) = held_reader();
    let opts = Opts {
        steer,
        ..Opts::default()
    };
    let mut w = Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts).await;
    let sent = w.send(CORRECTION);
    let (_, mut reply) = next_question(&mut questions).await;
    w.finish().await;
    w.host.echoes_next(&sent).await;
    timeout(TIMING.timeout(), reply.closed())
        .await
        .expect("the reading outlived its task");
    assert_eq!(w.fake().steered().unwrap(), [""; 0]);
    assert_eq!(w.saved_texts(), [TASK, CORRECTION]);
    w.end().await;
}

#[tokio::test]
async fn a_withdrawn_message_cannot_steer() {
    let (steer, mut questions) = held_reader();
    let opts = Opts {
        steer,
        ..Opts::default()
    };
    let mut w = Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts).await;
    let withdrawn = w.send(CORRECTION);
    let (_, mut reply) = next_question(&mut questions).await;
    w.host.send(Command::WithdrawWaiting {
        message_id: withdrawn.message_id,
    });
    timeout(TIMING.timeout(), reply.closed())
        .await
        .expect("still reading a message I took back");
    let kept = w.send(DETAIL);
    answer(next_question(&mut questions).await, "now");
    assert_eq!(w.wait_steered().await.0, kept.message_id);
    assert_eq!(w.fake().steered().unwrap(), [DETAIL]);
    w.finish().await;
    assert_eq!(w.saved_texts(), [TASK]);
    w.end().await;
}

#[tokio::test]
async fn a_message_in_another_chat_never_steers() {
    let (steer, asked) = reader("now");
    let opts = Opts {
        steer,
        ..Opts::default()
    };
    let mut w = Working::start(RuntimeKind::Pi, FakeSteering::Takes, opts).await;
    let other = message(&new_id(), CORRECTION);
    w.host.send_message(&other);
    w.steer(DETAIL).await;
    w.host.wait_line(&[&other]).await;
    assert_eq!(
        *asked.lock().unwrap(),
        [(TASK.to_owned(), DETAIL.to_owned())]
    );
    w.finish().await;
    w.host.echoes_next(&other).await;
    assert_eq!(w.fake().steered().unwrap(), [DETAIL]);
    w.end().await;
}

#[tokio::test]
async fn a_scheduled_task_is_never_steered() {
    let (steer, asked) = reader("now");
    let (fixture, mut host) = approval_host(Opts {
        steer,
        ..Opts::default()
    })
    .await;
    let schedule = scheduled_turn(&mut host).await;
    let mine = message(&schedule.conversation_id, CORRECTION);
    host.send_message(&mine);
    host.wait_line(&[&mine]).await;
    waits::never("a scheduled task is steered", || {
        !asked.lock().unwrap().is_empty() || !fixture.fakes.pi.steered().unwrap().is_empty()
    })
    .await;
    fixture.fakes.pi.release_turns().unwrap();
    host.echoes_next(&mine).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// `steering` does not take the message: it waits, and the task goes on.
async fn stays_queued(kind: RuntimeKind, steering: FakeSteering, reason: &str) {
    let opts = Opts {
        steer: reader("now").0,
        ..Opts::default()
    };
    let mut w = Working::start(kind, steering, opts).await;
    let sent = w.send(CORRECTION);
    w.host.wait_logged(&format!("refused: {reason}")).await;
    w.host.wait_line(&[&sent]).await;
    assert_eq!(w.fake().prompted().len(), 1, "{steering:?}: sent again");
    w.finish().await;
    w.host.echoes_next(&sent).await;
    assert_eq!(w.fake().steered().unwrap(), [""; 0]);
    assert_eq!(w.fake().prompted().len(), 2, "{steering:?}");
    assert_eq!(w.saved_texts(), [TASK, CORRECTION]);
    w.end().await;
}

#[tokio::test]
async fn a_refused_steer_leaves_the_message_queued() {
    stays_queued(RuntimeKind::Pi, FakeSteering::Refuses, "failed").await;
    stays_queued(RuntimeKind::Hermes, FakeSteering::Refuses, "not_confirmed").await;
}

#[tokio::test]
async fn an_agent_without_steering_only_queues() {
    let without = FakeSteering::Unadvertised;
    stays_queued(RuntimeKind::Pi, without, "not_advertised").await;
}

/// A working Hermes that keeps a message about the task, sent after one for later: both messages.
async fn kept_by_hermes(steering: FakeSteering) -> (Working, WaitingPrompt, WaitingPrompt) {
    let opts = Opts {
        steer: reader("now").0,
        ..Opts::default()
    };
    let w = Working::start(RuntimeKind::Hermes, steering, opts).await;
    let (later, kept) = (w.send(OTHER), w.send(CORRECTION));
    let hermes = w.fixture.fakes.hermes.clone();
    wait_until("Hermes keeps the message", || {
        hermes.kept().unwrap() == [CORRECTION]
    })
    .await;
    (w, later, kept)
}

/// Hermes starts it by itself, before what was sent earlier, and EVY never sends it.
#[tokio::test]
async fn a_message_hermes_queued_runs_once() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
    w.host.wait_line(&[&later, &kept]).await;
    w.finish().await;
    w.host.echoes_next(&kept).await;
    w.host.echoes_next(&later).await;
    assert_eq!(w.saved_texts(), [TASK, CORRECTION, OTHER]);
    // One prompt each, all in one session that never had to be imported again.
    let sessions = w.fake().prompted();
    assert_eq!(sessions.len(), 3);
    assert!(sessions.iter().all(|session| *session == sessions[0]));
    assert!(w.fake().imports().is_empty());
    w.end().await;
}

/// The app has the message in line until Hermes shows that it runs it, by an event or by a step
/// that overtakes the first one.
#[tokio::test]
async fn a_message_hermes_queued_waits_until_hermes_runs_it() {
    for by_a_step in [false, true] {
        let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
        w.finish_before_kept(&[&later, &kept]).await;
        let line = [OTHER, CORRECTION].map(|text| (text.to_owned(), false));
        assert_eq!(saved_line(&w.fixture.dir), line);
        if by_a_step {
            let session = w.host.snap().runtime.session_id.unwrap();
            let step = w.host.hook(session).ask("page", call("mail_page"));
            let question = w.host.questions(1).await;
            let snap = w.host.wait_line(&[&later]).await;
            assert_eq!(snap.active_turn.unwrap().user_text, CORRECTION);
            w.host.answer(&question, OwnerDecision::Decline);
            assert!(denied(&step.await.unwrap().unwrap(), reason("declined")));
        }
        w.fake().release_kept().unwrap();
        w.host.echoes_next(&kept).await;
        w.host.echoes_next(&later).await;
        assert_eq!(w.started(), [TASK, CORRECTION, OTHER]);
        w.end().await;
    }
}

/// As any message in line: Hermes had not shown that it ran it.
#[tokio::test]
async fn a_message_hermes_queued_waits_again_after_quitting() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
    w.finish_before_kept(&[&later, &kept]).await;
    w.host.send(Command::Shutdown);
    w.host.wait_logged("shutdown requested").await;
    w.fake().release_kept().unwrap();
    w.host.wait_done().await;
    assert_eq!(w.started(), [TASK]);
    let failed = |e: &Event| matches!(e, Event::TurnFailed { .. });
    assert!(!w.host.seen.iter().any(failed));
    let Working { fixture, host, .. } = w;
    drop(host);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, [later.clone(), kept.clone()]);
    host.echoes_next(&later).await;
    host.echoes_next(&kept).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// The Hermes that kept it is gone, so EVY sends it again, in the order I sent it.
#[tokio::test]
async fn a_message_hermes_queued_waits_again_after_a_crash() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
    w.host.kill().await;
    let Working { fixture, host, .. } = w;
    drop(host);
    fixture.fakes.hermes.release_turns().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    assert_eq!(host.snap().waiting, [later.clone(), kept.clone()]);
    host.echoes_next(&later).await;
    host.echoes_next(&kept).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// The session Hermes ran it in also holds the stopped task, which the chat does not.
#[tokio::test]
async fn a_message_kept_by_a_stopped_task_leaves_its_session_dirty() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
    let chat = w.chat.clone();
    assert!(w.host.stop(&chat).await.cancelled);
    w.host.wait_started().await;
    w.fake().release_turns().unwrap();
    let ran = w.host.finish(&chat).await;
    assert_eq!(ran.ok(), FAKE.replies.echo(&kept.text));
    w.host.echoes_next(&later).await;
    assert_eq!(w.saved_texts(), [CORRECTION, OTHER]);
    let imported = w.fake().imports();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].turns.len(), 1, "only what the chat has");
    w.end().await;
}

/// The answer that says so comes only after the task ended.
#[tokio::test]
async fn a_message_the_ended_task_had_taken_is_not_run_again() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::TakesLate).await;
    let ended = w.finish().await.turn_id.unwrap();
    assert_eq!(w.wait_steered().await, (kept.message_id, ended));
    w.host.echoes_next(&later).await;
    assert_eq!(w.saved_texts(), [TASK, OTHER]);
    let saved = w.host.saved_turns(&w.chat);
    let steering = SteeringMessage {
        text: CORRECTION.to_owned(),
        reply_bytes: saved[0].assistant_text.len(),
        tool_calls: 0,
    };
    assert_eq!(saved[0].steering, [steering]);
    assert_eq!(w.started(), [TASK, OTHER], "no turn of its own");
    w.end().await;
}

/// It goes with the task I stopped, which is not saved.
#[tokio::test]
async fn a_message_the_stopped_task_had_taken_is_not_run_again() {
    let (mut w, later, kept) = kept_by_hermes(FakeSteering::TakesLate).await;
    let chat = w.chat.clone();
    assert!(w.host.stop(&chat).await.cancelled);
    w.fake().release_turns().unwrap();
    assert_eq!(w.wait_steered().await.0, kept.message_id);
    w.host.echoes_next(&later).await;
    assert_eq!(w.saved_texts(), [OTHER]);
    assert_eq!(w.started(), [TASK, OTHER], "no turn of its own");
    w.end().await;
}

/// Hermes has the message when I take it back, before or after the task ended. Its turn is stopped,
/// and the app is told nothing of it.
#[tokio::test]
async fn a_withdrawn_message_hermes_queued_is_stopped_unseen() {
    for task_ended in [false, true] {
        let (mut w, later, kept) = kept_by_hermes(FakeSteering::Queues).await;
        if task_ended {
            w.finish_before_kept(&[&later, &kept]).await;
        }
        w.host.send(Command::WithdrawWaiting {
            message_id: kept.message_id,
        });
        w.host.wait_line(&[&later]).await;
        if task_ended {
            w.fake().release_kept().unwrap();
        } else {
            w.finish().await;
        }
        let after_task = w.host.pos;
        w.host.echoes_next(&later).await;
        let shown = |e: &&Event| !matches!(e, Event::Log(_) | Event::StoreChanged);
        let next = w.host.seen[after_task..].iter().find(shown);
        assert!(
            matches!(next, Some(Event::TurnStarted { user_text, .. }) if user_text == OTHER),
            "{next:?}"
        );
        assert_eq!(w.started(), [TASK, OTHER]);
        assert_eq!(w.saved_texts(), [TASK, OTHER]);
        w.end().await;
    }
}

#[tokio::test]
async fn no_steer_is_sent_while_a_permission_question_waits() {
    let mut w = Working::steered(Opts::default()).await;
    let session = w.host.snap().runtime.session_id.unwrap();
    let hook = w.host.hook(session);
    let waiting = hook.ask("page", call("mail_page"));
    let question = w.host.questions(1).await;
    let sent = w.send("yes go ahead");
    w.host.wait_line(&[&sent]).await;
    waits::never("the message steers or answers the question", || {
        !w.fake().steered().unwrap().is_empty() || waiting.is_finished()
    })
    .await;
    assert_eq!(
        w.host.snap().pending_approvals,
        std::slice::from_ref(&question)
    );

    w.host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert_eq!(w.wait_steered().await.0, sent.message_id);
    w.finish().await;
    w.end().await;
}

/// The new reading is of everything I said, and a step waits for it.
#[tokio::test]
async fn what_i_asked_for_is_read_again_after_a_steer() {
    let (started, mut readings) = mpsc::unbounded_channel();
    let intent: IntentScript = Arc::new(move |text: &str| {
        let (reply, answer) = oneshot::channel::<()>();
        started.send((text.to_owned(), reply)).unwrap();
        Box::pin(async move { answer.await.ok().and(None) })
    });
    let mut w = Working::steered(Opts {
        intent: Some(intent),
        ..Opts::default()
    })
    .await;
    let session = w.host.snap().runtime.session_id.unwrap();
    let hook = w.host.hook(session);
    let mut said = TASK.to_owned();
    for (at, added) in [None, Some(CORRECTION), Some(DETAIL)]
        .into_iter()
        .enumerate()
    {
        if let Some(added) = added {
            w.steer(added).await;
            said = format!("{said}\n\n{added}");
        }
        let step = hook.ask(&format!("write-{at}"), call("workspace_write"));
        let (text, reply) = (timeout(TIMING.timeout(), readings.recv()).await)
            .expect("what I asked for is read")
            .unwrap();
        assert_eq!(text, said);
        waits::never("the step goes ahead unread", || step.is_finished()).await;
        reply.send(()).unwrap();
        assert!(allowed(&step.await.unwrap().unwrap()));
    }
    w.finish().await;
    w.end().await;
}

/// A turn on the message of the fixture intent `case`, steered until everything I said is the
/// text of `after`.
async fn steered_request(after: &str) -> (HostFixture, Host, Hook, String) {
    let taxes = &FX.approvals.intents["taxes"];
    let all = &FX.approvals.intents[after].text;
    let correction = all.strip_prefix(&taxes.text).unwrap().trim();
    let (fixture, mut host) = approval_host(Opts {
        intent: Some(scripted_intent()),
        steer: reader("now").0,
        ..Opts::default()
    })
    .await;
    let (chat, hook) = host.streaming_request(taxes).await;
    // The first message alone covers it.
    hook.run("before", call("taxly_page")).await;
    host.send_message(&message(&chat, correction));
    host.wait_event(|e| matches!(e, Event::PromptSteered { .. }))
        .await;
    (fixture, host, hook, chat)
}

#[tokio::test]
async fn a_steer_can_forbid_a_step_the_first_message_allowed() {
    let (_fixture, mut host, hook, chat) = steered_request("taxes_then_forbidden").await;
    let reply = hook.check("after", call("taxly_page")).await;
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The new reading words the request differently, and it still is the one already used.
#[tokio::test]
async fn a_spent_permission_stays_spent_after_a_steer() {
    let (_fixture, mut host, hook, chat) = steered_request("taxes_with_a_detail").await;
    let waiting = hook.ask("after", call("taxly_page"));
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn the_notice_line_is_never_shown() {
    let opts = Opts {
        steer: reader("now").0,
        ..Opts::default()
    };
    let mut w = Working::start(RuntimeKind::Hermes, FakeSteering::Takes, opts).await;
    w.steer(CORRECTION).await;
    // `finish` compares the whole reply as it was streamed.
    w.finish().await;
    let saved = w.host.saved_turns(&w.chat);
    assert_eq!(saved[0].assistant_text, FAKE.replies.echo(TASK));
    let notice = &HERMES_SESSION.steer.taken;
    let shown = |e: &Event| format!("{e:?}").contains(notice.trim());
    assert!(!w.host.seen.iter().any(shown));
    w.end().await;
}

#[tokio::test]
async fn a_steered_turn_is_saved_with_its_steering_messages() {
    let mut w = Working::steered(Opts::default()).await;
    w.steer(CORRECTION).await;
    w.steer(DETAIL).await;
    w.finish().await;
    let [turn] = <[_; 1]>::try_from(w.host.store.turns(&w.chat).unwrap()).unwrap();
    assert_eq!(turn.user_text, TASK);
    let texts: Vec<_> = turn.steering.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, [CORRECTION, DETAIL]);
    // The app was told the same, each message after the text it stands behind.
    let (mut shown, mut told) = (0, Vec::new());
    for event in &w.host.seen {
        match event {
            Event::Chunk {
                kind: ChunkKind::Message,
                text,
                ..
            } => shown += text.len(),
            Event::PromptSteered { message, .. } => {
                assert_eq!((message.reply_bytes, message.tool_calls), (shown, 0));
                told.push(message.clone());
            }
            _ => {}
        }
    }
    assert_eq!(told, turn.steering);
    // The app reads the same.
    let history = w.host.open(&w.chat).await;
    assert_eq!(history.turns[0].steering, turn.steering);
    w.end().await;
}

#[tokio::test]
async fn a_steered_turn_is_handed_to_the_other_agent_whole() {
    let mut w = Working::steered(Opts::default()).await;
    w.steer(CORRECTION).await;
    w.finish().await;
    w.host.switch(RuntimeKind::Hermes).await;
    let chat = w.chat.clone();
    w.host.prompt(Some(&chat), OTHER).await.ok();
    let imported = w.fixture.fakes.hermes.imports();
    let turn = &w.host.store.turns(&chat).unwrap()[0];
    let handed = &imported[0].turns[0].user_text;
    assert_eq!(*handed, said(TASK, &turn.steering));
    assert!(handed.starts_with(TASK) && handed.ends_with(CORRECTION));
    w.end().await;
}
