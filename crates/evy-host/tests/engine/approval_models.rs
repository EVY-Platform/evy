//! The local models behind a check: the request's intent and the classifier.

use evy_host::api::ClassifierStatus;
use evy_host::engine::fetched_library_dir;

use super::*;

#[tokio::test]
async fn approval_intent_runs_on_every_interactive_turn_at_its_first_native_step() {
    let scripted = scripted_intent();
    let (script, calls) = counted_intent(move |text| futures::executor::block_on(scripted(text)));
    let opts = Opts {
        intent: Some(script),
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

/// A failed extraction (no answer, evidence that is not the owner's words, a
/// timeout) supplies nothing: the tax page asks as it would without any extraction, and the
/// owner's prohibition is not inferred.
#[tokio::test]
async fn approval_a_failed_extraction_leaves_ordinary_policy() {
    let case = &FX.approvals.intents["prohibited_taxes"];
    // Another request's candidates: their evidence is not in this message.
    let foreign = FX.approvals.intents["bank"].candidates.to_string();
    let failures: [(&str, IntentScript); 3] = [
        ("missing", Arc::new(|_| Box::pin(std::future::ready(None)))),
        (
            "not the owner's words",
            Arc::new(move |_| Box::pin(std::future::ready(Some(foreign.clone())))),
        ),
        ("timeout", Arc::new(|_| Box::pin(std::future::pending()))),
    ];
    for (why, script) in failures {
        let opts = Opts {
            intent: Some(script),
            ..short_approvals()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming_request(case).await;
        let waiting = hook.ask("open", call("taxly_page"));
        let question = host.questions(1).await;
        assert_eq!(
            (question.kind, question.risk),
            (ApprovalKind::Access, ApprovalRisk::Medium),
            "{why}"
        );
        host.answer(&question, OwnerDecision::Decline);
        assert!(
            denied(&waiting.await.unwrap().unwrap(), reason("declined")),
            "{why}"
        );
        assert!(
            allowed(&hook.check("write", call("workspace_write")).await),
            "{why}"
        );
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn approval_stop_cancels_an_unfinished_extraction() {
    let (started, mut calls) = mpsc::unbounded_channel();
    let opts = Opts {
        intent: Some(Arc::new(move |_| {
            let (reply, pending) = oneshot::channel();
            started.send(reply).unwrap();
            Box::pin(async move { pending.await.ok() })
        })),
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

fn scripted_classifier(answer: &'static str) -> ClassifierScript {
    Arc::new(move |_inputs| {
        let json = FX.approvals.predictions[answer].to_string();
        Box::pin(std::future::ready(Some(json)))
    })
}

/// The reply handle of the next call a scripted model gets.
async fn next_call(
    calls: &mut mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) -> oneshot::Sender<String> {
    (timeout(TIMING.timeout(), calls.recv()).await)
        .expect("the model was called in time")
        .expect("the engine is running")
}

/// A classifier whose every answer the test gives through the reply handle it receives.
fn held_classifier() -> (
    ClassifierScript,
    mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) {
    let (started, calls) = mpsc::unbounded_channel();
    let script: ClassifierScript = Arc::new(move |_inputs| {
        let (reply, answer) = oneshot::channel();
        started.send(reply).unwrap();
        Box::pin(async move { answer.await.ok() })
    });
    (script, calls)
}

/// A step the table lets go ahead asks when the classifier flags it; the history says EVY added
/// the check. One it clears goes ahead.
#[tokio::test]
async fn classifier_adds_a_check_the_table_did_not_need() {
    let opts = Opts {
        classifier: Some(scripted_classifier("flags_action")),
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
        classifier: Some(scripted_classifier("clears")),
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

#[tokio::test]
async fn classifier_timeout_and_late_answers_leave_the_table() {
    let (script, mut calls) = held_classifier();
    let opts = Opts {
        classifier: Some(script),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("write", call("workspace_write"));
    let late = next_call(&mut calls).await;
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    host.wait_logged("no answer from the local permission model")
        .await;
    // The scoring was given up: its answer has nowhere to go.
    assert!(late.is_closed());
    late.send(FX.approvals.predictions["flags_action"].to_string())
        .unwrap_err();
    assert!(host.snap().pending_approvals.is_empty());
    assert!(
        !(host.seen.iter())
            .any(|e| matches!(e, Event::Log(l) if l.message.contains("adds a check")))
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// An answer for an operation of an earlier turn never decides one of the next turn: the
/// earlier scoring is cancelled with its turn, and the new operation waits for its own.
#[tokio::test]
async fn classifier_answers_are_matched_by_operation() {
    let (script, mut calls) = held_classifier();
    let opts = Opts {
        classifier: Some(script),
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

#[tokio::test]
async fn classifier_unavailable_leaves_the_table_in_charge() {
    let missing = tempfile::tempdir().unwrap();
    for packaged in [None, Some(missing.path().to_owned())] {
        let opts = Opts {
            packaged_classifier: packaged.clone(),
            ..Opts::default()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let snap = host
            .wait_snap("the classifier unavailable", |s| {
                matches!(s.classifier, ClassifierStatus::Unavailable(_))
            })
            .await;
        if packaged.is_some() {
            let ClassifierStatus::Unavailable(why) = snap.classifier else {
                unreachable!()
            };
            assert!(why.contains("fetch-classifier.sh"), "{why}");
            host.wait_logged("the decision table alone decides").await;
        }
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        hook.run("write", call("workspace_write")).await;
        let waiting = hook.ask("page", call("mail_page"));
        let question = host.questions(1).await;
        assert_eq!(question.kind, ApprovalKind::Access);
        host.answer(&question, OwnerDecision::Decline);
        assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// The packaged bundle and the pinned library load at startup, off the engine loop.
#[tokio::test]
async fn classifier_packaged_loads_and_scores_ordinary_work() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let library = fetched_library_dir(&root, evy_test_support::environment::cargo_target_dir);
    let opts = Opts {
        packaged_classifier: Some(library.clone()),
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
