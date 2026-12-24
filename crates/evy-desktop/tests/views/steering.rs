//! Messages a running turn takes: where they stand in its reply, live and saved.

use evy_contracts::record::{SteeringMessage, TurnBody};
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::chat_view::Row;
use evy_host::api::{Event, ToolStatus, ToolView};
use gpui::{TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, click, finished, has, message, open_app, ready_snapshot, rows,
    save_turn, summary, turn_body, waiting,
};
use crate::waiting::replying_in_ferry_plans;

/// A message taken after `reply_bytes` of the reply and `tool_calls` tool calls.
fn at(reply_bytes: usize, tool_calls: usize, text: &str) -> SteeringMessage {
    SteeringMessage {
        text: text.into(),
        reply_bytes,
        tool_calls,
    }
}

fn steered(message_id: &str, message: SteeringMessage) -> Event {
    Event::PromptSteered {
        message_id: message_id.into(),
        turn_id: "t2".into(),
        message,
    }
}

/// Saves the turn `t2` of `c1`, which took `steering`.
fn save_steered_turn(fx: &Harness, reply: &str, steering: &[SteeringMessage]) {
    let body = TurnBody {
        steering: steering.to_vec(),
        ..turn_body("c1", "t2", "first", reply, RuntimeKind::Pi, 3_000)
    };
    save_turn(&fx.store, me(), body);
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
    fx.send(steered("m1", at(3, 1, "the blue one")));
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
    fx.send(steered("m2", at(7, 2, "later")));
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
    save_steered_turn(
        &fx,
        "One and two",
        &[at(3, 1, "the blue one"), at(7, 2, "later")],
    );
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

/// As after a restart, or from another host, whose places can be anything.
#[gpui::test]
fn a_saved_steered_turn_shows_its_steering_messages(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    let steering = [
        at(0, 0, "the blue one"),
        at(5, 0, "and last week"),
        at(2, 9, "again"),
        at(99, 0, "at last"),
    ];
    save_steered_turn(&fx, "Done été", &steering);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: first",
            "me: the blue one",
            "evy[Pi]: Done",
            "me: and last week",
            "me: again",
            "evy[Pi]: été",
            "me: at last",
        ]
    );
}
