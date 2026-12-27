//! Sending a prompt, the reply as it streams, and what is left once it finishes, fails or is
//! stopped.

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::Row;
use evy_host::api::{
    ChunkKind, Command, Event, HostSnapshot, RuntimeState, SwitchStatus, SwitchStep, TurnStage,
};
use evy_host::fresh::now_ms;
use gpui::{Entity, TestAppContext, VisualTestContext};
use tokio::sync::mpsc;

use crate::fixture::{me, peer};
use crate::harness::{
    add_conversation, add_turn, busy_in, click, composer_text, finished, has, label, message,
    open_app, open_conversation, open_ferry_plans, ready_snapshot, rows, summary,
};

#[gpui::test]
fn synced_turn_for_the_open_conversation_appears_once_above_the_streaming_reply(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));

    cx.simulate_input("what next?");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in("c1"), ["what next?"]);
    fx.start_user_turn("c1", "t3", "what next?", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c1".into(),
        kind: ChunkKind::Message,
        text: "Let me".into(),
    });
    cx.run_until_parked();

    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    let expected = vec![
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "streaming: Let me",
    ];
    assert_eq!(summary(&rows(&app, cx)), expected);

    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), expected);

    // My turn commits; StoreChanged can arrive before TurnFinished. Still exactly once.
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t3",
        "what next?",
        "Let me check.",
        RuntimeKind::Pi,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    let done = vec![
        "me: hi",
        "evy[Pi]: hello",
        "me: from b",
        "evy[Hermes from B]: answered on B",
        "me: what next?",
        "evy[Pi]: Let me check.",
    ];
    assert_eq!(summary(&rows(&app, cx)), done);
    fx.send(Event::TurnFinished {
        conversation_id: "c1".into(),
        turn_id: "t3".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), done);
}

#[gpui::test]
fn enter_sends_the_prompt_and_clears_the_composer(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("hello EVY");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in_new_chat(), ["hello EVY"]);
    assert_eq!(composer_text(&app, cx), "");

    cx.simulate_input("   ");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
}

#[gpui::test]
fn shift_enter_adds_a_line(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("one");
    cx.simulate_keystrokes("shift-enter");
    cx.simulate_input("two");
    assert_eq!(composer_text(&app, cx), "one\ntwo");
    assert!(fx.commands().is_empty());
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in_new_chat(), ["one\ntwo"]);
}

#[gpui::test]
fn chunks_stream_into_the_active_reply_of_a_new_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "tell me a story");
    fx.start_user_turn(&chat, "t-new1", "tell me a story", RuntimeKind::Hermes);
    for t in ["Once ", "upon ", "a **time**"] {
        fx.send(Event::Chunk {
            conversation_id: chat.clone(),
            kind: ChunkKind::Message,
            text: t.into(),
        });
    }
    // Thoughts never leak into the reply text.
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Thought,
        text: "hmm".into(),
    });
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some(chat.as_str()));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: tell me a story", "streaming: Once upon a **time**"]
    );
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), "tell me a story");

    fx.send(Event::Chunk {
        conversation_id: "other".into(),
        kind: ChunkKind::Message,
        text: "nope".into(),
    });
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: tell me a story", "streaming: Once upon a **time**"]
    );
}

#[gpui::test]
fn many_chunks_concatenate_and_a_hidden_chat_keeps_its_stream(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "open", "Open chat", 1_000);
    add_turn(
        &fx.store,
        me(),
        "open",
        "t-open",
        "stored question",
        "stored answer",
        RuntimeKind::Pi,
        2_000,
    );
    add_conversation(&fx.store, me(), "hidden", "Hidden chat", 3_000);
    add_turn(
        &fx.store,
        me(),
        "hidden",
        "t-hidden",
        "earlier",
        "earlier reply",
        RuntimeKind::Hermes,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-open");

    let open_stored = vec!["me: stored question", "evy[Pi]: stored answer"];
    assert_eq!(summary(&rows(&app, cx)), open_stored);

    let mut expected = String::new();
    fx.start_user_turn("open", "t-open-reply", "stream this", RuntimeKind::Pi);
    for i in 0..48 {
        let chunk = format!("c{i:02}-");
        expected.push_str(&chunk);
        fx.send(message("open", &chunk));
    }
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: stored question".to_string(),
            "evy[Pi]: stored answer".to_string(),
            "me: stream this".to_string(),
            format!("streaming: {expected}"),
        ]
    );

    let mut hidden = String::new();
    fx.start_user_turn(
        "hidden",
        "t-hidden-reply",
        "while you look elsewhere",
        RuntimeKind::Hermes,
    );
    for i in 0..48 {
        let chunk = format!("h{i:02}|");
        hidden.push_str(&chunk);
        fx.send(message("hidden", &chunk));
    }
    fx.send(message("open", "SHOULD-NOT-APPEAR"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("open"));
    assert_eq!(summary(&rows(&app, cx)), open_stored);

    click(cx, "conversation-hidden");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("hidden"));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: earlier".to_string(),
            "evy[Hermes]: earlier reply".to_string(),
            "me: while you look elsewhere".to_string(),
            format!("streaming: {hidden}"),
        ]
    );
}

#[gpui::test]
fn turn_finished_replaces_the_streaming_text_with_the_stored_turn(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "ping");
    fx.start_user_turn(&chat, "t9", "ping", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "po".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);

    // The engine stores the final text (which may differ from what streamed), then finishes.
    add_conversation(&fx.store, me(), &chat, "ping", 1_000);
    add_turn(
        &fx.store,
        me(),
        &chat,
        "t9",
        "ping",
        "pong",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: chat.clone(),
        turn_id: "t9".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "evy[Pi]: pong"]);
    app.read_with(cx, |a, cx| {
        let sidebar = a.sidebar().read(cx);
        assert_eq!(sidebar.conversations().len(), 1);
        assert_eq!(sidebar.selected(), Some(chat.as_str()));
    });
}

#[gpui::test]
fn a_late_finish_for_an_earlier_turn_keeps_the_current_stream(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "ping");
    fx.start_user_turn(&chat, "t-current", "ping", RuntimeKind::Pi);
    fx.send(message(&chat, "po"));
    cx.run_until_parked();
    fx.send(finished(&chat, "t-earlier"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).is_replying()));
}

#[gpui::test]
fn leaving_a_new_chat_mid_reply_offers_a_way_back_to_it_and_its_stop_button(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "plan my week");
    fx.start_user_turn(&chat, "t-new1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in(&chat));
    cx.run_until_parked();
    assert!(has(cx, "stop"));
    assert!(!has(cx, "show-reply"));

    // A new chat while the first reply streams: the reply's chat is not stored yet, so the
    // sidebar has no row for it. The composer offers the way back instead of Stop.
    click(cx, "new-chat");
    assert_eq!(open_conversation(&app, cx), None);
    assert!(!has(cx, "stop"));
    assert!(has(cx, "show-reply"));
    assert!(app.read_with(cx, |a, cx| a.sidebar().read(cx).conversations().is_empty()));

    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "gym".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            keeps_choice: false,
            step: SwitchStep::Drain,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert!(has(cx, "show-reply"));

    click(cx, "show-reply");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some(chat.as_str()));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: plan my week", "streaming: Monday: gym"]
    );
    let title = app.read_with(cx, |a, cx| a.chat().read(cx).title());
    assert_eq!(title.as_ref(), "plan my week");
    assert!(!has(cx, "show-reply"));
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    fx.send(Event::TurnFailed {
        conversation_id: chat,
        error: "Stopped.".into(),
        cancelled: true,
        said: false,
        returned: None,
    });
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(!has(cx, "show-reply"));
}

#[gpui::test]
fn a_stopped_partial_reply_no_longer_shows_it_is_replying(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "long one");
    fx.start_user_turn(&chat, "t-c2", "long one", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    cx.run_until_parked();
    let replying = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        rows(app, cx)
            .iter()
            .find_map(|r| match r {
                Row::Streaming { replying, .. } => Some(*replying),
                _ => None,
            })
            .expect("a streaming row")
    };
    assert!(replying(&app, cx));
    fx.send(Event::TurnFailed {
        conversation_id: chat,
        error: "Stopped.".into(),
        cancelled: true,
        said: false,
        returned: None,
    });
    cx.run_until_parked();
    assert!(!replying(&app, cx));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![
            "me: long one",
            "streaming: Part",
            "notice: I stopped this reply."
        ]
    );
}

#[gpui::test]
fn the_box_stays_open_however_a_send_ends_until_evy_closes(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };

    let chat = fx.send_in_new_chat(cx, "first");
    assert_eq!(reason(&app, cx), None);

    fx.send(Event::TurnFailed {
        conversation_id: chat.clone(),
        error: "EVY is getting ready. Try again in a moment.".into(),
        cancelled: false,
        said: false,
        returned: None,
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    assert_eq!(
        label(cx, "composer-hint").as_deref(),
        Some("EVY couldn't send that: EVY is getting ready. Try again in a moment.")
    );
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in(&chat), ["second"]);

    fx.start_user_turn(&chat, "t-cancel-2", "second", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    fx.set_snapshot(busy_in(&chat));
    cx.run_until_parked();
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);
    fx.send(Event::TurnFailed {
        conversation_id: chat.clone(),
        error: "Stopped.".into(),
        cancelled: true,
        said: false,
        returned: None,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    cx.simulate_input("third");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in(&chat), ["third"]);

    fx.start_user_turn(&chat, "t-cancel-3", "third", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "Half".into(),
    });
    fx.set_snapshot(busy_in(&chat));
    cx.run_until_parked();
    let (closed, _) = mpsc::unbounded_channel();
    drop(std::mem::replace(&mut fx.events, closed));
    cx.run_until_parked();
    let replying = rows(&app, cx).iter().any(|r| match r {
        Row::Streaming { replying, .. } => *replying,
        _ => false,
    });
    assert!(!replying, "a closed engine is not still replying");
    assert!(
        summary(&rows(&app, cx))
            .iter()
            .any(|r| r.contains("EVY closed"))
    );
    // The last snapshot still says `Busy`: the closure wins, and sending stays off.
    assert_eq!(
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
            .as_ref(),
        "EVY closed"
    );
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY closed. Open EVY again to send.")
    );
    cx.simulate_input("fourth");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
}

#[gpui::test]
fn show_reply_after_the_hidden_reply_finishes_or_fails(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "plan my week");
    fx.start_user_turn(&chat, "t1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: chat.clone(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in(&chat));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));

    add_conversation(&fx.store, me(), &chat, "plan my week", 1_000);
    add_turn(
        &fx.store,
        me(),
        &chat,
        "t1",
        "plan my week",
        "Monday: gym",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: chat.clone(),
        turn_id: "t1".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(!has(cx, "show-reply"));
    click(cx, &format!("conversation-{chat}"));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: plan my week", "evy[Pi]: Monday: gym"]
    );

    click(cx, "new-chat");
    let next = fx.send_in_new_chat(cx, "and Thursday");
    fx.start_user_turn(&next, "t-new2", "and Thursday", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: next.clone(),
        kind: ChunkKind::Message,
        text: "Thursday: ".into(),
    });
    fx.set_snapshot(busy_in(&next));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));
    fx.send(Event::TurnFailed {
        conversation_id: next,
        error: "the model stopped.".into(),
        cancelled: false,
        said: false,
        returned: None,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(
        !has(cx, "show-reply"),
        "a finished or failed reply has no Stop button to return to"
    );
    assert!(
        !summary(&rows(&app, cx))
            .iter()
            .any(|r| r.contains("Thursday") || r.contains("model stopped")),
        "the failure stays off the chat that is open"
    );
}

#[gpui::test]
fn a_paused_reply_keeps_its_text_and_shows_stop(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.start_user_turn("c1", "t2", "book it", RuntimeKind::Pi);
    fx.send(message("c1", "I found one"));
    fx.set_snapshot(busy_in("c1"));
    cx.run_until_parked();
    let shown = summary(&rows(&app, cx));
    assert!(at_work(&app, cx));

    fx.set_snapshot(paused_in("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), shown);
    assert_eq!(shown.last().unwrap(), "streaming: I found one");
    assert!(!at_work(&app, cx), "nobody works on a paused reply");
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert!(status.starts_with("Paused"), "{status}");
    click(cx, "stop");
    assert_eq!(fx.commands(), [Command::CancelTurn]);

    // It goes on in the same reply.
    fx.set_snapshot(busy_in("c1"));
    fx.send(message("c1", " and booked it"));
    cx.run_until_parked();
    assert!(at_work(&app, cx));
    let shown = summary(&rows(&app, cx));
    assert_eq!(
        shown.last().unwrap(),
        "streaming: I found one and booked it"
    );
}

#[gpui::test]
fn the_repeat_or_skip_question_stays_until_i_answer(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.start_user_turn("c1", "t2", "book it", RuntimeKind::Pi);
    fx.set_snapshot(paused_in("c1"));
    let texts = &REPAIR_TEXT.paused;
    let mut asked = EvyMessage {
        id: "q".into(),
        revision: 1,
        conversation_id: "c1".into(),
        created_at_ms: now_ms(),
        kind: MessageKind::UnsureAction,
        subject: "t2".into(),
        text: "Did it happen?".into(),
        progress: None,
        buttons: vec![
            MessageButton::answer("repeat", &texts.repeat),
            MessageButton::answer("skip", &texts.skip),
        ],
        details: None,
        open: true,
    };
    fx.store.save_message(&asked).unwrap();
    fx.send(Event::MessageChanged(asked.clone()));
    cx.run_until_parked();
    assert_eq!(label(cx, "message-q-repeat").as_deref(), Some("Repeat it"));
    assert_eq!(label(cx, "message-q-skip").as_deref(), Some("Skip it"));

    // Neither another chat, nor a message I send meanwhile, takes it away.
    click(cx, "new-chat");
    assert!(!has(cx, "message-q-skip"));
    click(cx, "conversation-c1");
    cx.simulate_input("and a hotel");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in("c1"), ["and a hotel"]);
    click(cx, "message-q-skip");
    let answer = Command::AnswerMessage {
        message: "q".into(),
        revision: 1,
        choice: "skip".into(),
    };
    assert_eq!(fx.commands(), [answer]);
    assert!(has(cx, "message-q-skip"), "EVY did not take the answer yet");

    asked.open = false;
    asked.revision = 2;
    fx.store.save_message(&asked).unwrap();
    fx.send(Event::MessageChanged(asked));
    cx.run_until_parked();
    assert!(!has(cx, "message-q-skip"));
}

/// The task of `conversation` waits for a part.
fn paused_in(conversation: &str) -> impl FnOnce(&mut HostSnapshot) {
    let busy = busy_in(conversation);
    move |s| {
        busy(s);
        s.runtime.state = RuntimeState::Ready;
        s.active_turn.as_mut().unwrap().stage = TurnStage::Paused;
    }
}

/// Whether the last reply shows that the agent works on it.
fn at_work(app: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    rows(app, cx)
        .iter()
        .any(|row| matches!(row, Row::Streaming { replying: true, .. }))
}
