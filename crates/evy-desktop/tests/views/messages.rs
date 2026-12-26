//! What EVY says and asks in a chat.

use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::Event;
use evy_host::fresh::now_ms;
use gpui::{TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_turn, click, finished, message, open_app, open_ferry_plans, ready_snapshot, rows,
    summary,
};

/// Something to read in the chat `chat`, written at `at`.
fn notice(chat: &str, text: &str, at: i64) -> EvyMessage {
    EvyMessage {
        id: text.to_owned(),
        revision: 1,
        conversation_id: chat.to_owned(),
        created_at_ms: at,
        kind: MessageKind::Notice,
        subject: text.to_owned(),
        text: text.to_owned(),
        progress: None,
        buttons: Vec::new(),
        details: None,
        open: false,
    }
}

/// The host says `said`, or changes it.
fn say(fx: &Harness, cx: &mut VisualTestContext, said: &EvyMessage) {
    fx.store.save_message(said).unwrap();
    fx.send(Event::MessageChanged(said.clone()));
    cx.run_until_parked();
}

#[gpui::test]
fn a_message_renders_between_turns_by_time(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    // Saved turns that began at 1,500 and 3,500.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "and",
        "then",
        RuntimeKind::Pi,
        4_000,
    );
    fx.store
        .save_message(&notice("c1", "between", 3_000))
        .unwrap();
    open_ferry_plans(&fx, cx);
    let saved = [
        "me: hi",
        "evy[Pi]: hello",
        "message: between",
        "me: and",
        "evy[Pi]: then",
    ];
    assert_eq!(summary(&rows(&app, cx)), saved);

    // One that comes while EVY replies stays between that reply and the next.
    fx.start_user_turn("c1", "t3", "more", RuntimeKind::Pi);
    fx.send(message("c1", "One"));
    cx.run_until_parked();
    say(&fx, cx, &notice("c1", "meanwhile", now_ms() + 1));
    let mut live = saved.to_vec();
    live.extend(["me: more", "streaming: One", "message: meanwhile"]);
    assert_eq!(summary(&rows(&app, cx)), live);
    fx.send(message("c1", " two"));
    cx.run_until_parked();
    live[6] = "streaming: One two";
    assert_eq!(summary(&rows(&app, cx)), live);
    fx.send(finished("c1", "t3"));
    cx.run_until_parked();

    // One of another chat is not shown, and starts that chat in the list.
    say(&fx, cx, &notice("c2", "elsewhere", now_ms()));
    assert!(!summary(&rows(&app, cx)).contains(&"message: elsewhere".to_owned()));
    click(cx, "conversation-c2");
    assert_eq!(summary(&rows(&app, cx)), ["message: elsewhere"]);
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), REPAIR_TEXT.messages.conversation);
}

#[gpui::test]
fn a_reply_that_a_message_tells_the_end_of_does_not_say_it_too(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.start_user_turn("c1", "t2", "book it", RuntimeKind::Pi);
    fx.send(message("c1", "I will"));
    cx.run_until_parked();
    say(&fx, cx, &notice("c1", "stopped unchecked", now_ms() + 1));
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "stopped unchecked".into(),
        cancelled: false,
        said: true,
        returned: None,
    });
    cx.run_until_parked();
    let shown = summary(&rows(&app, cx));
    let ended = [
        "me: book it",
        "streaming: I will",
        "message: stopped unchecked",
    ];
    assert_eq!(shown[2..], ended);
}
