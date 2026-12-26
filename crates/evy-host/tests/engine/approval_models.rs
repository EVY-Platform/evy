//! The local models behind a check: the request's intent and the classifier.

use evy_contracts::parts::{PartHealth, REPAIR_TEXT};
use evy_host::api::ClassifierStatus;
use evy_host::engine::fetched_library_dir;

#[path = "approval_models/program.rs"]
pub(super) mod program;

use super::pausing::breakable;
use super::steer::reader;
use super::waiting::message;
use super::*;

#[tokio::test]
async fn approval_intent_runs_on_every_interactive_turn_at_its_first_native_step() {
    let scripted = scripted_intent();
    let (script, calls) = counted_intent(move |text| futures::executor::block_on(scripted(text)));
    let opts = Opts {
        intent: script,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let page = call("taxly_page");
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    // Every interactive turn is read, with no setting to turn it off: a matched prohibition
    // denies opening the page each time. The turn is read once, at its first native step.
    for turn in 1..=2 {
        let (chat, hook) = host
            .streaming_request(&FX.approvals.intents["prohibited_taxes"])
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), turn - 1, "not before a step");
        let reply = hook.check("open", page).await;
        assert!(denied(&reply, deny), "{reply}");
        assert!(host.snap().pending_approvals.is_empty());
        assert!(allowed(&hook.check("write", call("workspace_write")).await));
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(calls.load(Ordering::SeqCst), turn);
    }
    // A turn that uses no native tool leaves the shared model to the agent.
    let (chat, _hook) = host
        .streaming_request(&FX.approvals.intents["prohibited_taxes"])
        .await;
    assert!(host.stop(&chat).await.cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    host.shutdown().await;
}

impl Host {
    /// What EVY gave back of my text with the task it ended.
    fn returned(&self) -> Option<&str> {
        self.seen.iter().find_map(|e| match e {
            Event::TurnFailed { returned, .. } => returned.as_deref(),
            _ => None,
        })
    }
}

/// How a reading of my request fails, the sentence the chat then says, and how often it was read.
fn failed_readings() -> [(&'static str, IntentScript, &'static str, usize); 5] {
    let answers = |json: Option<String>| -> IntentScript {
        Arc::new(move |_text| Box::pin(std::future::ready(json.clone())))
    };
    // Another request's candidates: their evidence is not in this message.
    let foreign = FX.approvals.intents["bank"].candidates.to_string();
    [
        ("unreachable", answers(None), "request_unanswered", 2),
        (
            "timeout",
            Arc::new(|_text| Box::pin(std::future::pending())),
            "request_unanswered",
            2,
        ),
        // Its model's address is not this computer's, which a second try does not change.
        (
            "not_loopback",
            answers(Some("not_loopback".to_owned())),
            "request_not_asked",
            1,
        ),
        (
            "invalid_reply",
            answers(Some("{}".to_owned())),
            "request",
            2,
        ),
        ("invalid_evidence", answers(Some(foreign)), "request", 2),
    ]
}

/// The prohibition in the message is lost with its reading, so no step may run without one.
#[tokio::test]
async fn an_unread_request_stops_the_task_and_returns_my_text() {
    let case = &FX.approvals.intents["prohibited_taxes"];
    for (how, answer, says, times) in failed_readings() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let intent: IntentScript = Arc::new(move |text| {
            counter.fetch_add(1, Ordering::SeqCst);
            answer(text)
        });
        let opts = Opts {
            intent,
            ..short_approvals()
        };
        let (fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming_request(case).await;
        let next = host.queue_next().await;
        let held = hook.ask("open", call("taxly_page"));
        host.ended_unchecked(&fixture, &chat, says, vec![held], next)
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), times, "{how}");
        assert_eq!(host.returned(), Some(case.text.as_str()), "{how}");
        host.shutdown().await;
    }
}

/// A reading that lists my request as a refusal contradicts itself. The rest of it decides nothing
/// either, a saved permission does not stand in for it, and the task stops.
#[tokio::test]
async fn a_reading_that_contradicts_itself_covers_nothing() {
    let case = &FX.approvals.intents["taxes"];
    let request = case.candidates["requests"][0].clone();
    let mut contradictory = case.candidates.clone();
    contradictory["exclusions"] = json!([{
        "operation": request["operation"],
        "target": request["target"],
        "evidence": request["evidence"],
    }]);
    let contradictory = contradictory.to_string();
    let neutral = neutral_intent();
    let intent: IntentScript = Arc::new(move |text| {
        if text == case.text {
            Box::pin(std::future::ready(Some(contradictory.clone())))
        } else {
            neutral(text)
        }
    });
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("save", call("taxly_page"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let saved = waiting.await.unwrap().unwrap();
    assert!(hook.report(&saved).await.is_some());
    // The permission is in force.
    hook.run("again", call("taxly_page")).await;
    assert!(host.stop(&chat).await.cancelled);

    let (chat, hook) = host.streaming_request(case).await;
    let next = host.queue_next().await;
    let held = hook.ask("open", call("taxly_page"));
    host.ended_unchecked(&fixture, &chat, "request", vec![held], next)
        .await;
    assert_eq!(host.returned(), Some(case.text.as_str()));
    host.shutdown().await;
}

#[tokio::test]
async fn an_unreachable_model_and_an_invalid_reading_give_different_causes() {
    for (how, intent, says, _) in failed_readings() {
        let opts = Opts {
            intent,
            ..short_approvals()
        };
        let (fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let next = host.queue_next().await;
        let held = hook.ask("write", call("workspace_write"));
        host.ended_unchecked(&fixture, &chat, says, vec![held], next)
            .await;
        host.wait_logged(&format!(
            "could not read what was asked in this turn ({how})"
        ))
        .await;
        host.wait_logged(match says {
            "request" => "(Request): what the check needs cannot be used",
            "request_not_asked" => "(Request): the model's address is not this computer's",
            _ => "(Request): the model did not answer",
        })
        .await;
        host.shutdown().await;
    }
}

#[tokio::test]
async fn a_second_reading_that_succeeds_shows_no_failure() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let case = &FX.approvals.intents["taxes"];
    let (chat, hook) = host.streaming_request(case).await;
    let waiting = hook.ask("open", call("taxly_page"));
    drop(next_call(&mut readings).await);
    next_call(&mut readings)
        .await
        .send(case.candidates.to_string())
        .unwrap();
    // My request covers the page, so nothing is asked.
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(allowed(&hook.check("write", call("workspace_write")).await));
    let snap = host.snap();
    assert!(snap.active_turn.is_some() && snap.pending_approvals.is_empty());
    assert!(readings.try_recv().is_err(), "read again");
    assert!(host.stop(&chat).await.cancelled);
    assert_eq!(host.returned(), None);
    host.shutdown().await;
}

/// How long a question to the model may take in a test that lets the first one run out and answers the
/// second. Both are real time, and the step they are for keeps the packaged one.
fn runs_out() -> Duration {
    FX.approvals.short.approval_timeout_ms
}

#[tokio::test]
async fn an_answer_to_the_first_reading_cannot_stand_for_the_second() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::tuned(|o| o.timing.intent.timeout = runs_out())
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let case = &FX.approvals.intents["prohibited_taxes"];
    let (chat, hook) = host.streaming_request(case).await;
    let waiting = hook.ask("open", call("taxly_page"));
    let first = next_call(&mut readings).await;
    let second = next_call(&mut readings).await;
    // The first ran out of time: a reading that finds nothing would let me be asked.
    let nothing = neutral_intent()(&case.text).await.unwrap();
    first.send(nothing).unwrap_err();
    second.send(case.candidates.to_string()).unwrap();
    let reply = waiting.await.unwrap().unwrap();
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The step that waited for the first reading is decided on the second one, of both messages.
#[tokio::test]
async fn a_reading_replaced_by_a_steering_message_is_dropped_on_its_first_attempt() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        steer: reader("now").0,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let both = &FX.approvals.intents["taxes_then_forbidden"];
    let asked = &FX.approvals.intents["taxes"];
    let (chat, hook) = host.streaming_request(asked).await;
    let waiting = hook.ask("open", call("taxly_page"));
    let first = next_call(&mut readings).await;
    let more = both.text.strip_prefix(&asked.text).unwrap().trim();
    host.send_message(&message(&chat, more));
    let second = next_call(&mut readings).await;
    // It would have allowed the step.
    first.send(asked.candidates.to_string()).unwrap_err();
    second.send(both.candidates.to_string()).unwrap();
    let reply = waiting.await.unwrap().unwrap();
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_page_name_that_arrives_after_its_question_was_replaced_is_not_cached() {
    let (started, mut names) = mpsc::unbounded_channel();
    let opts = Opts {
        pages: Some(Arc::new(move |_address, _title| {
            let (reply, answer) = oneshot::channel::<String>();
            started.send(reply).unwrap();
            Box::pin(async move { answer.await.ok() })
        })),
        ..Opts::tuned(|o| o.timing.page_subject.timeout = runs_out())
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("public_page"));
    let first = next_call(&mut names).await;
    let second = next_call(&mut names).await;
    // Its time ran out. A page about my mail would need my permission.
    first.send("email".to_owned()).unwrap_err();
    second.send("travel".to_owned()).unwrap();
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    hook.run("again", call("public_page")).await;
    assert!(names.try_recv().is_err(), "asked again");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Each was asked before the pause and would let the step after it through.
#[tokio::test]
async fn answers_from_before_the_pause_are_dropped() {
    let (intent, mut readings) = held_intent();
    let (_fixture, model, mut host) = breakable(Opts {
        intent,
        ..Opts::default()
    })
    .await;
    let forbids = &FX.approvals.intents["prohibited_taxes"];
    let allows = &FX.approvals.intents["taxes"];
    let (chat, hook) = host.streaming_request(forbids).await;
    let refused = hook.ask("open", call("taxly_page"));
    let old = next_call(&mut readings).await;
    let hook = host.break_and_go_on(&model, &chat).await;
    let reply = refused.await.unwrap().unwrap();
    assert!(denied(&reply, reason("paused")), "{reply}");

    let waiting = hook.ask("open", call("taxly_page"));
    let new = next_call(&mut readings).await;
    old.send(allows.candidates.to_string()).unwrap_err();
    new.send(forbids.candidates.to_string()).unwrap();
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_second_reading_that_cannot_end_in_time_is_not_started() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("write", call("workspace_write"));
    let first = next_call(&mut readings).await;
    // Less time is left than one reading may take.
    let left = FX.approvals.short.intent_timeout_ms;
    host.clock
        .advance(approval_timeout().checked_sub(left).unwrap());
    drop(first);
    host.ended_unchecked(&fixture, &chat, "request_unanswered", vec![held], next)
        .await;
    assert!(readings.try_recv().is_err(), "read again");
    assert_eq!(host.returned(), Some(FX.approvals.prompt.as_str()));
    host.shutdown().await;
}

/// The step that waited is gone, so nothing needs the reading until the next one, which has it made
/// afresh.
#[tokio::test]
async fn a_failed_reading_no_step_waits_for_does_not_stop_the_task() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("write", call("workspace_write"));
    let first = next_call(&mut readings).await;
    // The runtime gives the call up.
    waiting.abort();
    let left = async { while host.permissions().await.is_empty() {} };
    timeout(TIMING.timeout(), left)
        .await
        .expect("the step left");
    drop(first);
    host.wait_logged("could not read what was asked in this turn")
        .await;
    let waiting = hook.ask("again", call("workspace_write"));
    drop(next_call(&mut readings).await);
    let nothing = neutral_intent()(&FX.approvals.prompt).await.unwrap();
    next_call(&mut readings).await.send(nothing).unwrap();
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_stop_cancels_an_unfinished_extraction() {
    let (intent, mut calls) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["taxes"]).await;
    let waiting = hook.ask("open", call("taxly_page"));
    let mut reply = next_call(&mut calls).await;
    timeout(TIMING.timeout(), host.observed.next_projected())
        .await
        .expect("the operation was projected in time")
        .expect("the engine is running");
    // The turn's first step waits for the extraction.
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    timeout(TIMING.timeout(), reply.closed())
        .await
        .expect("extractor still running");
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    assert!(host.finish(&chat).await.cancelled);
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

/// The reply handle of the next call a scripted model gets.
pub(super) async fn next_call(
    calls: &mut mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) -> oneshot::Sender<String> {
    (timeout(TIMING.timeout(), calls.recv()).await)
        .expect("the model was called in time")
        .expect("the engine is running")
}

/// A reading of my request whose every answer the test gives through the reply handle it receives.
pub(super) fn held_intent() -> (
    IntentScript,
    mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) {
    let (started, readings) = mpsc::unbounded_channel();
    let held: IntentScript = Arc::new(move |_text| {
        let (reply, answer) = oneshot::channel();
        started.send(reply).unwrap();
        Box::pin(async move { answer.await.ok() })
    });
    (held, readings)
}

/// A classifier whose every answer the test gives through the reply handle it receives.
fn held_classifier() -> (
    TestClassifier,
    mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) {
    let (started, calls) = mpsc::unbounded_channel();
    let held = TestClassifier::Scripted(Arc::new(move |_inputs| {
        let (reply, answer) = oneshot::channel();
        started.send(reply).unwrap();
        Box::pin(async move { answer.await.ok() })
    }));
    (held, calls)
}

/// A step the table lets go ahead asks when the classifier flags it; the history says EVY added
/// the check. One it clears goes ahead.
#[tokio::test]
async fn classifier_adds_a_check_the_table_did_not_need() {
    let opts = Opts {
        classifier: scripted_classifier("flags_action"),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");
    let waiting = hook.ask("write", write);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    host.wait_logged("adds a check").await;
    let history = host.permissions().await;
    assert!(history.iter().any(|row| row.added_by_evy), "{history:#?}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;

    let opts = Opts {
        classifier: scripted_classifier("clears"),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("write", write).await;
    // Clearing never removes a check the table needs.
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// An answer for an operation of an earlier turn never decides one of the next turn: the
/// earlier scoring is cancelled with its turn, and the new operation waits for its own.
#[tokio::test]
async fn classifier_answers_are_matched_by_operation() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let first = hook.ask("write", call("workspace_write"));
    let mut earlier = next_call(&mut calls).await;
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    timeout(TIMING.timeout(), earlier.closed())
        .await
        .expect("scoring still running");
    assert!(denied(&first.await.unwrap().unwrap(), reason("cancelled")));
    assert!(host.finish(&chat).await.cancelled);
    assert!(host.snap().pending_approvals.is_empty());

    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let second = hook.ask("write", call("workspace_write"));
    let current = next_call(&mut calls).await;
    // The earlier answer is a flag; it cannot reach the new operation.
    earlier
        .send(FX.approvals.predictions["flags_action"].to_string())
        .unwrap_err();
    assert!(host.snap().pending_approvals.is_empty());
    current
        .send(FX.approvals.predictions["clears"].to_string())
        .unwrap();
    let reply = second.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// How the chat says a task ended because a check could not be made.
pub(super) fn unchecked(why: &str) -> &'static str {
    let texts = &REPAIR_TEXT.unchecked;
    match why {
        "score_in_time" => &texts.score_in_time,
        "inputs" => &texts.inputs,
        "page" => &texts.page,
        "page_in_time" => &texts.page_in_time,
        "request" => &texts.request,
        "request_unanswered" => &texts.request_unanswered,
        "request_unanswered_by_claude" => &texts.request_unanswered_by_claude,
        "request_not_asked" => &texts.request_not_asked,
        other => panic!("no text for {other}"),
    }
}

impl Host {
    /// A message that waits for the running turn.
    pub(super) async fn queue_next(&mut self) -> WaitingPrompt {
        let next = message(&new_id(), &FX.prompts.greeting);
        self.send_message(&next);
        self.wait_line(&[&next]).await;
        next
    }

    /// The task in `chat` ended because a check of a step could not be made: every call it `held` is
    /// refused, one notice in the chat says `why`, the reply leaves it to that, and nothing ran or was
    /// saved. `next` starts, and is stopped here.
    pub(super) async fn ended_unchecked(
        &mut self,
        fixture: &HostFixture,
        chat: &str,
        why: &str,
        held: Vec<tokio::task::JoinHandle<Option<Value>>>,
        next: WaitingPrompt,
    ) {
        for call in held {
            let reply = call.await.unwrap().expect("an answer");
            assert!(denied(&reply, reason("unavailable")), "{reply}");
        }
        let ended = self.finish(chat).await;
        assert_eq!(ended.error.as_deref(), Some(unchecked(why)));
        assert!(!ended.cancelled, "I did not stop it");
        let by_a_notice = (self.seen.iter()).any(|e| {
            matches!(e, Event::TurnFailed { conversation_id, said: true, .. }
                if conversation_id == chat)
        });
        assert!(by_a_notice, "the reply says it too");
        let notices = self.open(chat).await.messages;
        let texts: Vec<&str> = notices.iter().map(|notice| notice.text.as_str()).collect();
        assert_eq!(texts, [unchecked(why)]);
        assert!(self.turn_ids(chat).is_empty());
        let dispatched = permission_records(&fixture.dir)
            .operations_in(&FX.rollback.states.interrupted)
            .unwrap();
        assert_eq!(dispatched, Vec::<String>::new());
        self.wait_started().await;
        let running = self.wait_snap("the next message runs", |s| {
            s.active_turn.is_some() && s.waiting.is_empty()
        });
        let running = running.await.active_turn.unwrap();
        assert_eq!(running.message_id, Some(next.message_id));
        assert!(self.stop(&next.conversation_id).await.cancelled);
        self.wait_snap("no turn", |s| s.active_turn.is_none()).await;
    }
}

/// The ways a classifier can give no score.
#[derive(Clone, Copy, Debug)]
pub(super) enum NoScore {
    Silent,
    Failed,
    Malformed,
}

/// A classifier that fails every time, and how often it was asked.
pub(super) fn failing_classifier(how: NoScore) -> (TestClassifier, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let script = TestClassifier::Scripted(Arc::new(move |_inputs| {
        counter.fetch_add(1, Ordering::SeqCst);
        match how {
            NoScore::Silent => Box::pin(std::future::pending()),
            NoScore::Failed => Box::pin(std::future::ready(None)),
            NoScore::Malformed => {
                let answer = json!({"access": "maybe"}).to_string();
                Box::pin(std::future::ready(Some(answer)))
            }
        }
    }));
    (script, calls)
}

#[tokio::test]
async fn no_task_starts_while_the_classifier_starts() {
    let (ready, start) = oneshot::channel();
    let opts = Opts {
        classifier: TestClassifier::Starting(Box::pin(async move { start.await.unwrap() })),
        ..Opts::default()
    };
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let snap = host
        .wait_snap("only the classifier is not ready", |s| {
            matches!(&s.blocked, Some(Blocked::GettingReady { parts })
                if parts.iter().map(|part| part.id).eq([PartId::Classifier]))
        })
        .await;
    assert_eq!(snap.classifier, ClassifierStatus::Starting);
    assert_eq!(Some(host.held_then_withdrawn().await), snap.blocked);
    assert!(fixture.fakes.pi.prompted().is_empty());
    let TestClassifier::Scripted(clears) = scripted_classifier("clears") else {
        unreachable!()
    };
    assert!(ready.send(Ok(clears)).is_ok());
    host.wait_ready(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for step in ["workspace_write", "public_page"] {
        let reply = hook.check(step, call(step)).await;
        assert!(allowed(&reply), "{reply}");
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_step_does_not_wait_past_its_deadline_for_its_score() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("write", call("workspace_write"));
    let _score = next_call(&mut calls).await;
    host.clock.advance(approval_timeout());
    host.ended_unchecked(&fixture, &chat, "score_in_time", vec![held], next)
        .await;
    host.shutdown().await;
}

pub(super) fn approval_timeout() -> Duration {
    evy_host::config::Settings::defaults()
        .engine()
        .approvals
        .timeout
}

#[tokio::test]
async fn a_message_waits_while_the_classifier_did_not_start() {
    let missing = tempfile::tempdir().unwrap();
    let scripted = std::future::ready(Err("scripted".to_owned()));
    for (classifier, says) in [
        (TestClassifier::Starting(Box::pin(scripted)), "scripted"),
        (
            TestClassifier::Packaged(missing.path().to_owned()),
            "its library is missing",
        ),
    ] {
        let opts = Opts {
            classifier,
            ..Opts::default()
        };
        let fixture = HostFixture::new();
        let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
        let snap = host
            .wait_snap("the classifier failed", |s| {
                matches!(s.blocked, Some(Blocked::Failed { .. }))
            })
            .await;
        let ClassifierStatus::Failed(why) = snap.classifier else {
            unreachable!()
        };
        assert_eq!(why, says);
        let blocked = host.held_then_withdrawn().await;
        assert!(
            matches!(&blocked, Blocked::Failed { parts }
            if parts[0].id == PartId::Classifier
                && matches!(&parts[0].health, PartHealth::Failed { reason } if *reason == why)),
            "{blocked:?}"
        );
        assert!(fixture.fakes.pi.prompted().is_empty());
        host.shutdown().await;
    }
}

/// No answer in time, no answer at all and one the contract refuses are each no score.
#[tokio::test]
async fn a_classifier_timeout_is_retried_then_pauses_the_task() {
    for how in [NoScore::Silent, NoScore::Failed, NoScore::Malformed] {
        let (classifier, calls) = failing_classifier(how);
        let opts = Opts {
            classifier,
            ..Opts::default()
        };
        let (fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let next = host.queue_next().await;
        let refused = hook.ask("write", call("workspace_write"));
        host.paused_unchecked(&fixture, &chat, vec![refused], next)
            .await;
        // The last one is the check of the fix.
        assert_eq!(calls.load(Ordering::SeqCst), 3, "{how:?}");
        host.shutdown().await;
    }
}

#[tokio::test]
async fn a_late_score_cannot_run_a_refused_step() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("write", call("workspace_write"));
    let late = [next_call(&mut calls).await, next_call(&mut calls).await];
    // Each was given up: its answer has nowhere to go.
    for mut score in late {
        timeout(TIMING.timeout(), score.closed())
            .await
            .expect("still scoring");
        score
            .send(FX.approvals.predictions["clears"].to_string())
            .unwrap_err();
    }
    host.paused_unchecked(&fixture, &chat, vec![held], next)
        .await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_step_with_no_inputs_for_the_classifier_is_refused() {
    let opts = Opts {
        hooks: EngineHooks {
            no_classifier_inputs: Arc::new(true.into()),
            ..EngineHooks::default()
        },
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let refused = hook.ask("write", call("workspace_write"));
    host.ended_unchecked(&fixture, &chat, "inputs", vec![refused], next)
        .await;
    // Nothing is wrong with the classifier.
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    host.shutdown().await;
}

#[tokio::test]
async fn a_successful_retry_shows_no_failure() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("write", call("workspace_write"));
    drop(next_call(&mut calls).await);
    next_call(&mut calls)
        .await
        .send(FX.approvals.predictions["clears"].to_string())
        .unwrap();
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    let snap = host.snap();
    assert_eq!(snap.classifier, ClassifierStatus::Ready);
    assert!(snap.active_turn.is_some() && snap.pending_approvals.is_empty());
    // The step had its score: the next one starts again with its first try.
    let waiting = hook.ask("again", call("workspace_read"));
    drop(next_call(&mut calls).await);
    next_call(&mut calls)
        .await
        .send(FX.approvals.predictions["clears"].to_string())
        .unwrap();
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_held_call_with_its_score_is_not_allowed_after_the_classifier_failed() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let scored = hook.ask("page", call("mail_page"));
    next_call(&mut calls)
        .await
        .send(FX.approvals.predictions["clears"].to_string())
        .unwrap();
    let question = host.questions(1).await;
    let unscored = hook.ask("write", call("workspace_write"));
    for _ in 0..2 {
        drop(next_call(&mut calls).await);
    }
    host.wait_snap("the classifier failed", |s| {
        matches!(s.classifier, ClassifierStatus::Failed(_))
    })
    .await;
    host.answer(&question, OwnerDecision::Approve);
    host.paused_unchecked(&fixture, &chat, vec![scored, unscored], next)
        .await;
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn a_retry_that_cannot_end_in_time_is_not_started() {
    let (classifier, mut calls) = held_classifier();
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("write", call("workspace_write"));
    let first = next_call(&mut calls).await;
    // Less time is left than one try may take.
    let left = FX.approvals.short.page_subject_timeout_ms;
    host.clock
        .advance(approval_timeout().checked_sub(left).unwrap());
    drop(first);
    host.ended_unchecked(&fixture, &chat, "score_in_time", vec![held], next)
        .await;
    assert!(calls.try_recv().is_err(), "asked again");
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    host.shutdown().await;
}

/// The loop is held as it records one step, so the check that arrives next waits in the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn time_spent_queued_counts_against_the_call() {
    let held = Gate::new();
    let opts = Opts {
        hooks: EngineHooks {
            dispatch_gate: Some(held.gate.clone()),
            ..EngineHooks::default()
        },
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let first = hook.ask("write", call("workspace_write"));
    held.wait_held().await;
    let queued = hook.ask("read", call("workspace_read"));
    wait_until("the second check to arrive", || {
        host.observed.hook.queued() == 1
    })
    .await;
    host.clock.advance(approval_timeout());
    held.release_one();
    for late in [first, queued] {
        let reply = late.await.unwrap().unwrap();
        assert!(denied(&reply, reason("expired")), "{reply}");
    }
    // A check that arrives now has all its time.
    let waiting = hook.ask("after", call("workspace_read"));
    held.wait_held().await;
    held.release_one();
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Where `scripts/fetch-classifier.sh` put the native library.
pub(super) fn real_library() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fetched_library_dir(&root, evy_test_support::environment::cargo_target_dir)
}

/// The packaged bundle and the pinned library load at startup, off the engine loop.
#[tokio::test]
async fn classifier_packaged_loads_and_scores_ordinary_work() {
    let library = real_library();
    let opts = Opts {
        classifier: TestClassifier::Packaged(library.clone()),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let snap = host
        .wait_snap("the classifier started", |s| {
            s.classifier != ClassifierStatus::Starting
        })
        .await;
    assert_eq!(
        snap.classifier,
        ClassifierStatus::Ready,
        "no CatBoost library in {}: run scripts/fetch-classifier.sh",
        library.display()
    );
    host.wait_logged("the local permission model is ready")
        .await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("write", call("workspace_write")).await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The request that asks what I allowed does not fit its budget: asking again cannot help, so the task
/// ends at once and all I said in it comes back.
#[tokio::test]
async fn a_request_that_cannot_be_built_stops_the_task_and_returns_my_text() {
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = ["one", "two"].map(|id| hook.ask(id, call("workspace_write")));
    for _ in &held {
        timeout(TIMING.timeout(), host.observed.next_projected())
            .await
            .expect("both steps are held in time")
            .expect("the engine is running");
    }
    let reading = next_call(&mut readings).await;
    reading.send("oversized_request".to_owned()).unwrap();
    host.ended_unchecked(&fixture, &chat, "request", held.into(), next)
        .await;
    assert!(readings.try_recv().is_err(), "read again");
    assert_eq!(host.returned(), Some(FX.approvals.prompt.as_str()));
    host.shutdown().await;
}
