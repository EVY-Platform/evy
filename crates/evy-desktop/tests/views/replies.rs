//! Sending a prompt, the reply as it streams, and what is left once it finishes, fails or is
//! stopped.

use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::Row;
use evy_host::api::{ChunkKind, Command, Event, RuntimeState, SwitchStatus, SwitchStep};
use gpui::{Entity, TestAppContext, VisualTestContext};
use tokio::sync::mpsc;

use crate::fixture::{me, peer};
use crate::harness::{
    add_conversation, add_turn, busy_in, click, composer_text, finished, has, message, open_app,
    open_conversation, open_ferry_plans, ready_snapshot, rows, summary,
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
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "what next?".into()
        }]
    );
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
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "hello EVY".into()
        }]
    );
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
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: None,
            text: "one\ntwo".into()
        }]
    );
}

#[gpui::test]
fn chunks_stream_into_the_active_reply_of_a_new_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("tell me a story");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t-new1", "tell me a story", RuntimeKind::Hermes);
    for t in ["Once ", "upon ", "a **time**"] {
        fx.send(Event::Chunk {
            conversation_id: "new1".into(),
            kind: ChunkKind::Message,
            text: t.into(),
        });
    }
    // Thoughts never leak into the reply text.
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Thought,
        text: "hmm".into(),
    });
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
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
    cx.simulate_input("ping");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c9", "t9", "ping", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c9".into(),
        kind: ChunkKind::Message,
        text: "po".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);

    // The engine stores the final text (which may differ from what streamed), then finishes.
    add_conversation(&fx.store, me(), "c9", "ping", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c9",
        "t9",
        "ping",
        "pong",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "c9".into(),
        turn_id: "t9".into(),
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "evy[Pi]: pong"]);
    app.read_with(cx, |a, cx| {
        let sidebar = a.sidebar().read(cx);
        assert_eq!(sidebar.conversations().len(), 1);
        assert_eq!(sidebar.selected(), Some("c9"));
    });
}

#[gpui::test]
fn a_late_finish_for_an_earlier_turn_keeps_the_current_stream(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("ping");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c9", "t-current", "ping", RuntimeKind::Pi);
    fx.send(message("c9", "po"));
    cx.run_until_parked();
    fx.send(finished("c9", "t-earlier"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), vec!["me: ping", "streaming: po"]);
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).is_replying()));
}

#[gpui::test]
fn leaving_a_new_chat_mid_reply_offers_a_way_back_to_it_and_its_stop_button(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("plan my week");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t-new1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in("new1"));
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
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "gym".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Drain,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert!(has(cx, "show-reply"));

    click(cx, "show-reply");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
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
        conversation_id: "new1".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(!has(cx, "show-reply"));
}

#[gpui::test]
fn a_second_send_waits_for_the_first_reply_and_keeps_its_draft(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);

    // Two prompts before the engine says anything (the snapshot still reads Ready).
    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "first".into()
        }]
    );
    assert_eq!(composer_text(&app, cx), "second");
    click(cx, "send");
    assert!(fx.commands().is_empty());

    fx.start_user_turn("c1", "t2", "first", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c1".into(),
        kind: ChunkKind::Message,
        text: "One".into(),
    });
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: hi", "evy[Pi]: hello", "me: first", "streaming: One"]
    );

    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "first",
        "One.",
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "c1".into(),
        turn_id: "t2".into(),
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "second".into()
        }]
    );
}

#[gpui::test]
fn a_stopped_partial_reply_no_longer_shows_it_is_replying(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("long one");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c2", "t-c2", "long one", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c2".into(),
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
        conversation_id: "c2".into(),
        error: "Stopped.".into(),
        cancelled: true,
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
fn the_sending_flag_clears_however_a_send_ends(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };

    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is still replying. You can send once it's done.")
    );

    fx.send(Event::TurnFailed {
        conversation_id: "c-refused".into(),
        error: "EVY is getting ready. Try again in a moment.".into(),
        cancelled: false,
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);

    fx.start_user_turn("c-cancel", "t-cancel-2", "second", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c-cancel".into(),
        kind: ChunkKind::Message,
        text: "Part".into(),
    });
    fx.set_snapshot(busy_in("c-cancel"));
    cx.run_until_parked();
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);
    fx.send(Event::TurnFailed {
        conversation_id: "c-cancel".into(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    cx.simulate_input("third");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.commands().len(), 1);

    fx.start_user_turn("c-cancel", "t-cancel-3", "third", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "c-cancel".into(),
        kind: ChunkKind::Message,
        text: "Half".into(),
    });
    fx.set_snapshot(busy_in("c-cancel"));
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
    cx.simulate_input("plan my week");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new1", "t1", "plan my week", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new1".into(),
        kind: ChunkKind::Message,
        text: "Monday: ".into(),
    });
    fx.set_snapshot(busy_in("new1"));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));

    add_conversation(&fx.store, me(), "new1", "plan my week", 1_000);
    add_turn(
        &fx.store,
        me(),
        "new1",
        "t1",
        "plan my week",
        "Monday: gym",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::TurnFinished {
        conversation_id: "new1".into(),
        turn_id: "t1".into(),
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert!(!has(cx, "show-reply"));
    click(cx, "conversation-new1");
    assert_eq!(
        summary(&rows(&app, cx)),
        vec!["me: plan my week", "evy[Pi]: Monday: gym"]
    );

    click(cx, "new-chat");
    cx.simulate_input("and Thursday");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("new2", "t-new2", "and Thursday", RuntimeKind::Pi);
    fx.send(Event::Chunk {
        conversation_id: "new2".into(),
        kind: ChunkKind::Message,
        text: "Thursday: ".into(),
    });
    fx.set_snapshot(busy_in("new2"));
    cx.run_until_parked();
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));
    fx.send(Event::TurnFailed {
        conversation_id: "new2".into(),
        error: "the model stopped.".into(),
        cancelled: false,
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
