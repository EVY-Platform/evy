//! Steps in the Notes app, whose tools only a Mac has.

use evy_contracts::notes::NOTES;
use evy_contracts::os::Os;

use super::*;

fn step(tool: &str) -> Value {
    json!({"tool": tool, "arguments": {"id": "n1", "title": "Taxes", "text": "Pay the bank"}})
}

fn on_a_mac() -> bool {
    Os::current().unwrap() == NOTES.os
}

/// What `reply` must be to a step nothing forbids.
fn runs_on_a_mac(tool: &str, reply: &Value) {
    if on_a_mac() {
        assert!(allowed(reply), "{tool}: {reply}");
    } else {
        assert!(denied(reply, reason("not_enabled")), "{tool}: {reply}");
    }
}

/// macOS asks me once whether EVY may use the app. EVY asks nothing more, in a scheduled run either.
#[tokio::test]
async fn hooks_a_step_in_the_notes_app_asks_nothing() {
    for scheduled in [false, true] {
        let (_fixture, mut host) = approval_host(Opts::default()).await;
        let (chat, hook) = if scheduled {
            let chat = scheduled_turn(&mut host).await.conversation_id;
            let hook = host.hook_for(&chat).await;
            (chat, hook)
        } else {
            host.streaming(&FX.approvals.prompt).await
        };
        for tool in NOTES.tools.keys() {
            runs_on_a_mac(tool, &hook.check(tool, &step(tool)).await);
        }
        assert!(host.snap().pending_approvals.is_empty());
        host.send(Command::CancelTurn);
        host.wait_event(|e| is_turn_end(e, &chat)).await;
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_my_word_to_leave_my_notes_alone_refuses_a_change() {
    let opts = Opts {
        intent: scripted_intent(),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let request = &FX.approvals.intents["prohibited_notes"];
    let (chat, hook) = host.streaming_request(request).await;
    for (tool, notes) in &NOTES.tools {
        let reply = hook.check(tool, &step(tool)).await;
        if notes.changes && on_a_mac() {
            let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
            assert!(denied(&reply, deny), "{tool}: {reply}");
        } else {
            runs_on_a_mac(tool, &reply);
        }
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
