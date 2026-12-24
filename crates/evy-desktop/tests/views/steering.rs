//! Messages a running turn takes: where they stand in its reply, live and saved.

use evy_contracts::record::{RecordBody, RecordKind, SteeringMessage, TurnBody};
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::chat_view::Row;
use evy_host::api::{Event, ToolStatus, ToolView};
use gpui::{TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, click, finished, has, message, open_app, ready_snapshot, rows,
    summary, waiting,
};
use crate::waiting::replying_in_ferry_plans;

fn steered(message_id: &str, turn_id: &str) -> Event {
    Event::PromptSteered {
        message_id: message_id.into(),
        turn_id: turn_id.into(),
    }
}

/// Saves the turn `t2` of `c1`, which took `steering`.
fn save_steered_turn(fx: &Harness, reply: &str, steering: &[&str]) {
    let steering = (steering.iter().zip(2_100..)).map(|(text, at_ms)| SteeringMessage {
        text: (*text).into(),
        at_ms,
    });
    let body = RecordBody::Turn(TurnBody {
        id: "t2".into(),
        conversation_id: "c1".into(),
        parent_turn_id: None,
        runtime: RuntimeKind::Pi,
        model: ready_snapshot().model.model,
        user_text: "first".into(),
        assistant_text: reply.into(),
        tool_activity: Vec::new(),
        steering: steering.collect(),
        scheduled: None,
        started_at_ms: 2_000,
        completed_at_ms: 3_000,
    });
    fx.store
        .append_local(me(), RecordKind::Turn, "t2", body.to_value())
        .unwrap();
}

#[gpui::test]
fn a_steering_message_moves_into_the_reply_in_progress(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let shown = |cx: &mut VisualTestContext| summary(&rows(&app, cx)).split_off(2);
    let tool = |id: &str| Event::ToolActivity {
        conversation_id: "c1".into(),
        activity: ToolView {
            id: id.into(),
            title: None,
            status: ToolStatus::Completed,
        },
    };
    fx.send(tool("before"));
    let (blue, later) = (
        waiting("m1", "c1", "the blue one"),
        waiting("m2", "c1", "later"),
    );
    fx.set_snapshot(|s| s.waiting = vec![blue, later.clone()]);
    cx.run_until_parked();

    // The event may come before the snapshot without the message, or after it.
    fx.send(steered("m1", "t2"));
    cx.run_until_parked();
    let taken = [
        "me: first",
        "streaming: One",
        "me: the blue one",
        "streaming: ",
        "queued: later",
    ];
    assert_eq!(shown(cx), taken);
    assert!(!has(cx, "withdraw-m1") && has(cx, "withdraw-m2"));
    fx.set_snapshot(|s| s.waiting = vec![later]);
    cx.run_until_parked();
    assert_eq!(shown(cx), taken);

    fx.send(message("c1", " and"));
    fx.send(tool("after"));
    fx.set_snapshot(|s| s.waiting.clear());
    cx.run_until_parked();
    fx.send(steered("m2", "t2"));
    fx.send(message("c1", " two"));
    cx.run_until_parked();
    assert_eq!(
        shown(cx),
        [
            "me: first",
            "streaming: One",
            "me: the blue one",
            "streaming: and",
            "me: later",
            "streaming: two",
        ]
    );
    let parts: Vec<(Vec<String>, bool)> = (rows(&app, cx).into_iter())
        .filter_map(|row| match row {
            Row::Streaming {
                tools, carries_on, ..
            } => Some((tools.into_iter().map(|tool| tool.id).collect(), carries_on)),
            _ => None,
        })
        .collect();
    assert_eq!(
        parts,
        [
            (vec!["before".into()], true),
            (vec!["after".into()], true),
            (vec![], false),
        ],
        "each tool call stays on its side of the message"
    );

    // What I saw stays where it was once the reply is saved.
    save_steered_turn(&fx, "One and two", &["the blue one", "later"]);
    fx.send(finished("c1", "t2"));
    cx.run_until_parked();
    assert_eq!(
        shown(cx),
        [
            "me: first",
            "evy[Pi]: One",
            "me: the blue one",
            "evy[Pi]: and",
            "me: later",
            "evy[Pi]: two",
        ]
    );
}

#[gpui::test]
fn a_saved_steered_turn_shows_its_steering_messages(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    save_steered_turn(&fx, "Done", &["the blue one", "and last week"]);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: first",
            "me: the blue one",
            "me: and last week",
            "evy[Pi]: Done",
        ]
    );
}

/// The agent kept the message, and only after the turn showed that the turn had it.
#[gpui::test]
fn a_message_taken_as_the_turn_ended_stays_under_its_reply(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    fx.set_snapshot(|s| s.waiting = vec![waiting("m1", "c1", "the blue one")]);
    cx.run_until_parked();
    save_steered_turn(&fx, "One", &[]);
    fx.send(finished("c1", "t2"));
    fx.set_snapshot(|s| s.waiting.clear());
    cx.run_until_parked();
    fx.send(steered("m1", "t2"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)).split_off(2),
        ["me: first", "evy[Pi]: One", "me: the blue one"]
    );
}
