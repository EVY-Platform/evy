//! Calls of a tool in no enabled group: one EVY does not know, and one of a group that is off.

use super::approval_decisions::policy_reason;
use super::approval_models::{NoScore, failing_classifier, next_call};
use super::*;

#[tokio::test]
async fn a_tool_of_a_group_i_turned_off_is_still_refused() {
    let settings = evy_host::config::Settings::defaults()
        .with_native_tools(RuntimeKind::Pi, &FX.rollback.browser_only)
        .unwrap();
    let opts = Opts {
        settings: Some(settings),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for name in ["workspace_read", "command"] {
        let reply = hook.check(name, call(name)).await;
        assert!(denied(&reply, reason("not_enabled")), "{name}: {reply}");
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Its question comes only once my request is read, and what I forbade refuses it.
#[tokio::test]
async fn a_tool_evy_does_not_know_is_scored_and_waits_for_the_reading() {
    let forbidden = &FX.approvals.intents["prohibited_taxes"];
    let allowed_all = &FX.approvals.intents["taxes"];
    for (case, asks) in [(allowed_all, true), (forbidden, false)] {
        let (started, mut readings) = mpsc::unbounded_channel();
        let scored = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&scored);
        let opts = Opts {
            intent: Arc::new(move |_| {
                let (reply, answer) = oneshot::channel::<String>();
                started.send(reply).unwrap();
                Box::pin(async move { answer.await.ok() })
            }),
            classifier: TestClassifier::Scripted(Arc::new(move |_inputs| {
                counter.fetch_add(1, Ordering::SeqCst);
                let clears = FX.approvals.predictions["clears"].to_string();
                Box::pin(std::future::ready(Some(clears)))
            })),
            ..Opts::default()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming_request(case).await;
        let waiting = hook.ask("unknown", call("unknown_tool"));
        let reading = next_call(&mut readings).await;
        wait_until("the step is scored", || scored.load(Ordering::SeqCst) == 1).await;
        let snaps = host.snapshot.clone();
        waits::never("decided before the reading", || {
            waiting.is_finished() || !snaps.borrow().pending_approvals.is_empty()
        })
        .await;
        reading.send(case.candidates.to_string()).unwrap();
        if asks {
            let question = host.questions(1).await;
            host.answer(&question, OwnerDecision::Decline);
            assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        } else {
            let reply = waiting.await.unwrap().unwrap();
            let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
            assert!(denied(&reply, deny), "{reply}");
            assert!(host.snap().pending_approvals.is_empty());
        }
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// The step's score is clear and I saved a permission, and still only my yes to this one call runs it.
#[tokio::test]
async fn a_tool_evy_does_not_know_is_asked_about_every_time() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("taxes", call("taxly_page"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;

    let unknown = call("unknown_tool");
    let tool = unknown["tool"].as_str().unwrap();
    let words = APPROVAL_TEXT["questions"]["unknown_tool"]["question"]
        .as_str()
        .unwrap();
    let asks = fill(words, &[("runtime", "Pi"), ("tool", tool)]);
    for id in ["first", "second"] {
        let waiting = hook.ask(id, unknown);
        let question = host.questions(1).await;
        assert_eq!(question.question, asks);
        assert!(question.details.contains(tool));
        assert_eq!(
            decisions(&question),
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        assert!(!waiting.is_finished(), "{id} ran before my yes");
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().unwrap();
        assert!(allowed(&reply), "{id}: {reply}");
        assert!(hook.report(&reply).await.is_some());
    }
    assert_eq!(host.snap().grants.len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_tool_evy_does_not_know_is_refused_when_its_score_fails() {
    let (classifier, calls) = failing_classifier(NoScore::Failed);
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("unknown", call("unknown_tool"));
    host.ended_unchecked(&fixture, &chat, "score", vec![held], next)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    host.shutdown().await;
}

#[tokio::test]
async fn a_scheduled_task_is_refused_a_tool_evy_does_not_know() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    let reply = hook.check("unknown", call("unknown_tool")).await;
    let why = reply["reason"].as_str().unwrap();
    assert!(!allowed(&reply) && why.contains(policy_reason("unresolved_action")));
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    host.wait_event(|e| is_turn_end(e, &chat)).await;
    host.shutdown().await;
}
