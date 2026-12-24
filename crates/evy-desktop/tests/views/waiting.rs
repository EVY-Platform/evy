//! Messages sent while EVY is working: where they show, how one is taken back, and what a full line
//! does with one.

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Event, HostSnapshot, RuntimeState, SwitchStatus, SwitchStep};
use gpui::{TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, busy_in, click, composer_text, disabled, has, label, message,
    open_app, open_conversation, open_ferry_plans, ready_snapshot, rows, summary, waiting,
};

const LINE_FULL: &str =
    "EVY is holding as many messages as it can. Send this one when a reply has finished.";

/// Opens the saved chat `c1`, where EVY is part way through a reply.
fn replying_in_ferry_plans(fx: &Harness, cx: &mut VisualTestContext) {
    open_ferry_plans(fx, cx);
    reply_in_c1(fx, cx);
}

fn reply_in_c1(fx: &Harness, cx: &mut VisualTestContext) {
    fx.start_user_turn("c1", "t2", "first", RuntimeKind::Pi);
    fx.send(message("c1", "One"));
    fx.set_snapshot(busy_in("c1"));
    cx.run_until_parked();
}

fn idle(s: &mut HostSnapshot) {
    s.runtime.state = RuntimeState::Ready;
    s.active_turn = None;
}

#[gpui::test]
fn a_queued_message_shows_under_the_reply_in_progress(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    fx.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", "c1", "second"),
            waiting("m2", "elsewhere", "not here"),
            waiting("m3", "c1", "third"),
        ];
    });
    cx.run_until_parked();
    // The reply goes on above the line.
    fx.send(message("c1", " and two"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One and two",
            "queued: second",
            "queued: third",
        ]
    );
    assert!(has(cx, "withdraw-m1") && has(cx, "withdraw-m3"));
    assert!(!has(cx, "withdraw-m2"));

    // The front message's turn starts: it loses its mark.
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.start_user_turn("c1", "t3", "second", RuntimeKind::Pi);
    fx.set_snapshot(|s| s.waiting = vec![waiting("m3", "c1", "third")]);
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: second",
            "streaming: ",
            "queued: third",
        ]
    );
    assert!(!has(cx, "withdraw-m1"));
}

#[gpui::test]
fn i_can_send_while_evy_is_replying(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    // Two messages before the engine says anything.
    for text in ["first", "second"] {
        cx.simulate_input(text);
        cx.simulate_keystrokes("enter");
    }
    let ids: Vec<String> = fx
        .commands()
        .into_iter()
        .map(|command| match command {
            Command::SendPrompt { message_id, .. } => message_id,
            other => panic!("not a prompt: {other:?}"),
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);

    reply_in_c1(&fx, cx);
    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    assert_eq!(reason, None);
    assert!(has(cx, "stop"));
    cx.simulate_input("third");
    assert!(!disabled(cx, "send"));
    click(cx, "send");
    assert_eq!(fx.sent_in("c1"), ["third"]);
    assert_eq!(composer_text(&app, cx), "");

    // EVY's reply is in another chat.
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));
    let chat = fx.send_in_new_chat(cx, "fourth");
    assert_ne!(chat, "c1");
}

#[gpui::test]
fn i_can_send_until_a_switch_waits_for_the_reply_to_end(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let reason =
        |cx: &mut VisualTestContext| app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    // While the next runtime is prepared, this one goes on as before.
    let switch = |step| SwitchStatus {
        from: RuntimeKind::Pi,
        to: RuntimeKind::Hermes,
        step,
        started_at_ms: 0,
        error: None,
    };
    fx.set_snapshot(|s| s.switch = Some(switch(SwitchStep::Prepare)));
    cx.run_until_parked();
    assert_eq!(reason(cx), None);
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.switch = Some(switch(SwitchStep::Drain));
    });
    cx.run_until_parked();
    assert!(reason(cx).is_some());
}

#[gpui::test]
fn withdraw_removes_a_queued_message(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let (second, third) = (waiting("m1", "c1", "second"), waiting("m2", "c1", "third"));
    fx.set_snapshot(|s| s.waiting = vec![second, third.clone()]);
    cx.run_until_parked();
    click(cx, "withdraw-m1");
    let withdraw = Command::WithdrawWaiting {
        message_id: "m1".into(),
    };
    assert_eq!(fx.commands(), [withdraw]);
    fx.set_snapshot(|s| s.waiting = vec![third]);
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One",
            "queued: third",
        ]
    );
    assert!(!has(cx, "withdraw-m1"));
}

#[gpui::test]
fn a_refused_message_returns_to_the_box(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(busy_in("elsewhere"));
    cx.run_until_parked();
    let chat = fx.send_in_new_chat(cx, "one too many");
    assert_eq!(composer_text(&app, cx), "");
    let refused = Event::PromptRefused {
        message_id: "m1".into(),
        conversation_id: chat.clone(),
        text: "one too many".into(),
    };
    fx.send(refused.clone());
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "one too many");
    assert_eq!(label(cx, "composer-hint").as_deref(), Some(LINE_FULL));
    assert!(rows(&app, cx).is_empty());
    assert!(has(cx, "empty-title"), "still a new chat");

    // Sent again, it goes to the same chat and the notice goes. What I type meanwhile is kept.
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in(&chat), ["one too many"]);
    assert_ne!(label(cx, "composer-hint").as_deref(), Some(LINE_FULL));
    cx.simulate_input("and this");
    fx.send(refused);
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "one too many\nand this");
}

#[gpui::test]
fn a_queued_message_survives_switching_chats(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c2", "Groceries", 500);
    replying_in_ferry_plans(&fx, cx);
    fx.set_snapshot(|s| s.waiting = vec![waiting("m1", "c1", "second")]);
    cx.run_until_parked();

    click(cx, "conversation-c2");
    assert!(rows(&app, cx).is_empty());
    assert!(!has(cx, "withdraw-m1"));

    click(cx, "conversation-c1");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One",
            "queued: second",
        ]
    );
    assert!(has(cx, "withdraw-m1"));
}

#[gpui::test]
fn a_chat_with_only_waiting_messages_is_listed(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    click(cx, "new-chat");
    let chat = fx.send_in_new_chat(cx, "plan my week");
    let row = format!("conversation-{chat}");
    assert_eq!(open_conversation(&app, cx).as_ref(), Some(&chat));
    fx.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", "c1", "second"),
            waiting("m2", &chat, "plan my week"),
            waiting("m3", &chat, "and my weekend"),
        ];
    });
    cx.run_until_parked();
    // A saved chat keeps its one row, below the chat that is not saved.
    let top = |cx: &mut VisualTestContext, id: &str| crate::harness::element_bounds(cx, id).top();
    assert!(top(cx, &row) < top(cx, "conversation-c1"));

    click(cx, "conversation-c1");
    click(cx, &row);
    assert_eq!(open_conversation(&app, cx).as_ref(), Some(&chat));
    assert_eq!(
        summary(&rows(&app, cx)),
        ["queued: plan my week", "queued: and my weekend"]
    );
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), "plan my week");

    fx.set_snapshot(|s| {
        idle(s);
        s.waiting.clear();
    });
    cx.run_until_parked();
    assert!(!has(cx, &row), "nothing of that chat is left");
}
