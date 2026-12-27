//! Messages sent while EVY is working: where they show, how one is taken back, and what becomes of one
//! that is refused or runs next. `steering` has the ones a running turn takes.

use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus};
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::Row;
use evy_host::api::{
    ActiveTurn, Command, Event, HostSnapshot, PromptRefusal, RuntimeState, SwitchStatus, SwitchStep,
};
use gpui::{Entity, TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, add_turn, busy_in, click, composer_text, disabled, finished, has,
    label, message, open_app, open_conversation, open_ferry_plans, ready_snapshot, rows, summary,
    waiting,
};

const LINE_FULL: &str = "20 messages are already waiting. This one is back in the box.";

/// Opens the saved chat `c1`, where EVY is part way through a reply.
pub(crate) fn replying_in_ferry_plans(fx: &Harness, cx: &mut VisualTestContext) {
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
        said: false,
        returned: None,
    });
    let second = waiting("m1", "c1", "second");
    fx.start_turn_of(&second, "t3", RuntimeKind::Pi);
    fx.set_snapshot(|s| s.waiting = vec![waiting("m3", "c1", "third")]);
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One and two",
            "notice: I stopped this reply.",
            "me: second",
            "streaming: ",
            "queued: third",
        ]
    );
    assert!(!has(cx, "withdraw-m1"));
}

/// The note under each message shown in the open chat.
fn notes(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
    let marks: Vec<_> = (rows(app, cx).into_iter())
        .filter_map(|row| match row {
            Row::Mine { waiting, .. } => waiting,
            _ => None,
        })
        .collect();
    for mark in &marks {
        let drawn = has(cx, &format!("cannot-steer-{}", mark.message_id));
        assert_eq!(drawn, mark.note.is_some(), "{mark:?}");
    }
    let notes = marks.into_iter().map(|mark| mark.note);
    notes.map(|note| note.map(String::from)).collect()
}

/// The notes under two messages in the open chat, behind one for another chat, during a turn as
/// `adjust` leaves it.
fn notes_during(
    cx: &mut TestAppContext,
    adjust: impl FnOnce(&mut ActiveTurn),
) -> Vec<Option<String>> {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    fx.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", "elsewhere", "not here"),
            waiting("m2", "c1", "second"),
            waiting("m3", "c1", "third"),
        ];
        let turn = s.active_turn.as_mut().unwrap();
        turn.runtime = RuntimeKind::Hermes;
        adjust(turn);
    });
    cx.run_until_parked();
    notes(&app, cx)
}

#[gpui::test]
fn only_my_task_in_the_open_chat_on_a_runtime_without_steering_has_the_note(
    cx: &mut TestAppContext,
) {
    let note = Some("Hermes can't be corrected mid-task".to_owned());
    assert_eq!(notes_during(cx, |_| {}), [note, None]);
    let none = [None, None];
    assert_eq!(notes_during(cx, |t| t.runtime = RuntimeKind::Pi), none);
    assert_eq!(notes_during(cx, |t| t.scheduled = true), none);
    let elsewhere = |t: &mut ActiveTurn| t.conversation_id = "elsewhere".into();
    assert_eq!(notes_during(cx, elsewhere), none);
}

/// Withdrawn, or started as the next turn: the message after it is then the first.
#[gpui::test]
fn the_note_moves_to_the_next_message(cx: &mut TestAppContext) {
    let note = Some("Hermes can't be corrected mid-task".to_owned());
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let [second, third, fourth] = [("m1", "second"), ("m2", "third"), ("m3", "fourth")]
        .map(|(id, text)| waiting(id, "c1", text));
    fx.set_snapshot(|s| {
        s.active_turn.as_mut().unwrap().runtime = RuntimeKind::Hermes;
        s.waiting = vec![second, third.clone(), fourth.clone()];
    });
    cx.run_until_parked();
    assert_eq!(notes(&app, cx), [note.clone(), None, None]);

    click(cx, "withdraw-m1");
    assert_eq!(fx.commands().len(), 1);
    fx.set_snapshot(|s| s.waiting = vec![third.clone(), fourth.clone()]);
    cx.run_until_parked();
    assert_eq!(notes(&app, cx), [note.clone(), None]);

    fx.send(finished("c1", "t2"));
    fx.start_turn_of(&third, "t3", RuntimeKind::Hermes);
    fx.set_snapshot(|s| {
        s.active_turn.as_mut().unwrap().message_id = Some("m2".into());
        s.waiting = vec![fourth];
    });
    cx.run_until_parked();
    assert_eq!(notes(&app, cx), [note]);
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
    let sent = fx.sent();
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0].message_id, sent[1].message_id);

    reply_in_c1(&fx, cx);
    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    assert_eq!(reason, None);
    assert!(has(cx, "stop"));
    cx.simulate_input("third");
    assert!(!disabled(cx, "send"));
    click(cx, "send");
    let third = fx.sent();
    let [third] = third.as_slice() else {
        panic!("{third:?}")
    };
    assert_eq!((&*third.conversation_id, &*third.text), ("c1", "third"));
    assert_eq!(composer_text(&app, cx), "");
    // It stands under the reply, which goes on.
    fx.set_snapshot(|s| s.waiting = vec![third.clone()]);
    fx.send(message("c1", " and two"));
    cx.run_until_parked();
    let shown = summary(&rows(&app, cx));
    assert_eq!(
        shown[shown.len() - 3..],
        ["me: first", "streaming: One and two", "queued: third"]
    );
    assert!(has(cx, "stop"));

    // One that EVY does not take comes back, and the reply still goes on.
    cx.simulate_input("too many");
    click(cx, "send");
    let [refused] = fx.sent().try_into().unwrap();
    fx.send(Event::PromptRefused {
        message_id: refused.message_id,
        conversation_id: refused.conversation_id,
        text: refused.text,
        reason: PromptRefusal::LineFull { limit: 20 },
    });
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "too many");
    assert_eq!(label(cx, "composer-hint").as_deref(), Some(LINE_FULL));
    assert_eq!(summary(&rows(&app, cx)), shown);
    assert!(has(cx, "stop"));

    // EVY's reply is in another chat.
    click(cx, "new-chat");
    assert!(has(cx, "show-reply"));
    let chat = fx.send_in_new_chat(cx, "fourth");
    assert_ne!(chat, "c1");
}

#[gpui::test]
fn i_can_send_while_a_switch_waits_for_the_reply_to_end(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    for step in [SwitchStep::Prepare, SwitchStep::Drain] {
        let to = RuntimeKind::Hermes;
        fx.set_snapshot(|s| {
            s.switch = Some(SwitchStatus {
                from: RuntimeKind::Pi,
                to,
                keeps_choice: false,
                step,
                started_at_ms: 0,
                error: None,
            });
            if step == SwitchStep::Drain {
                s.runtime.state = RuntimeState::Draining;
                s.blocked = Some(Blocked::Switching { to });
            }
        });
        cx.run_until_parked();
        let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
        assert_eq!(reason, None, "{step:?}");
        cx.simulate_input("next");
        cx.simulate_keystrokes("enter");
        assert_eq!(fx.sent_in("c1"), ["next"], "{step:?}");
    }
}

/// While a task runs that is what it waits for. After it, the mark follows what holds the work back.
#[gpui::test]
fn a_waiting_message_names_what_it_waits_for(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let mark = |cx: &mut VisualTestContext, f: &dyn Fn(&mut HostSnapshot)| {
        fx.set_snapshot(f);
        cx.run_until_parked();
        assert!(has(cx, "withdraw-m1"));
        label(cx, "waits-m1").unwrap()
    };
    let to = RuntimeKind::Hermes;
    let during = mark(cx, &|s| {
        s.waiting = vec![waiting("m1", "c1", "second")];
        s.blocked = Some(Blocked::Switching { to });
    });
    assert_eq!(during, "Queued");
    let broken = |name: &str| PartStatus {
        id: PartId::LocalModel,
        name: name.into(),
        health: PartHealth::Failed {
            reason: "it is gone".into(),
        },
        step: None,
        waits_for: None,
        sub_checks: Vec::new(),
        checked: None,
    };
    for (blocked, says) in [
        (
            Some(Blocked::Switching { to }),
            "Waiting for the switch to Hermes",
        ),
        (
            Some(Blocked::SwitchingBack {
                to: RuntimeKind::Pi,
            }),
            "Waiting until EVY is back on Pi",
        ),
        (
            Some(Blocked::Updating { tool: "Pi".into() }),
            "Waiting for the update of Pi",
        ),
        (
            Some(Blocked::GettingReady { parts: Vec::new() }),
            "Waiting until EVY is ready",
        ),
        (
            Some(Blocked::Failed {
                parts: vec![broken("the model EVY thinks with"), broken("Pi")],
            }),
            "Waiting until the model EVY thinks with works again",
        ),
        (Some(Blocked::Closing), "Waiting until EVY is opened again"),
        (None, "Queued"),
    ] {
        let mark = mark(cx, &|s| {
            idle(s);
            s.blocked.clone_from(&blocked);
        });
        assert_eq!(mark, says);
    }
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

/// Also when I look at another chat by then: that one's box and notice are left alone, and the chat is
/// listed, saved or not, so that I find the text again.
#[gpui::test]
fn a_refused_message_returns_to_its_own_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.set_snapshot(busy_in("elsewhere"));
    cx.run_until_parked();
    click(cx, "new-chat");
    let chat = fx.send_in_new_chat(cx, "one too many");
    assert_eq!(composer_text(&app, cx), "");
    let refused = Event::PromptRefused {
        message_id: "m1".into(),
        conversation_id: chat.clone(),
        text: "one too many".into(),
        reason: PromptRefusal::LineFull { limit: 20 },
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
    click(cx, "conversation-c1");
    assert_eq!(composer_text(&app, cx), "");
    cx.simulate_input("for c1");
    fx.send(refused);
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "for c1");
    assert_ne!(label(cx, "composer-hint").as_deref(), Some(LINE_FULL));

    click(cx, &format!("conversation-{chat}"));
    assert_eq!(open_conversation(&app, cx), Some(chat));
    assert_eq!(composer_text(&app, cx), "one too many\nand this");
    assert_eq!(label(cx, "composer-hint").as_deref(), Some(LINE_FULL));
    click(cx, "conversation-c1");
    assert_eq!(composer_text(&app, cx), "for c1");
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

/// EVY drains before a switch: a message I send then waits below the reply, which goes on.
#[gpui::test]
fn a_message_sent_during_a_switch_leaves_the_reply_running(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let to = RuntimeKind::Hermes;
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.blocked = Some(Blocked::Switching { to });
    });
    cx.run_until_parked();
    cx.simulate_input("second");
    cx.simulate_keystrokes("enter");
    let sent = fx.sent();
    assert_eq!(sent.len(), 1);
    fx.set_snapshot(|s| s.waiting = sent);
    fx.send(message("c1", " and two"));
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One and two",
            "queued: second",
        ]
    );
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).is_replying()));
}

#[gpui::test]
fn a_refused_message_says_why(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "one too many");
    for (reason, notice) in [
        (
            PromptRefusal::TooLong { limit: 32_768 },
            "This message is too long for EVY to check (over 32,768 bytes). It is back in the box. \
             Shorten it and send it again.",
        ),
        (PromptRefusal::LineFull { limit: 20 }, LINE_FULL),
        (
            PromptRefusal::NotSaved,
            "EVY could not save this message, so it did not send it. It is back in the box.",
        ),
    ] {
        fx.send(Event::PromptRefused {
            message_id: "m1".into(),
            conversation_id: chat.clone(),
            text: "one too many".into(),
            reason,
        });
        cx.run_until_parked();
        assert_eq!(label(cx, "composer-hint").as_deref(), Some(notice));
    }
}

#[gpui::test]
fn a_reply_that_ends_early_stays_above_the_next_one(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c2", "Groceries", 500);
    replying_in_ferry_plans(&fx, cx);
    let fail = |fx: &Harness| {
        fx.send(Event::TurnFailed {
            conversation_id: "c1".into(),
            error: "the model stopped.".into(),
            cancelled: false,
            said: false,
            returned: None,
        });
    };
    fail(&fx);
    fx.start_user_turn("c1", "t3", "second", RuntimeKind::Pi);
    fx.send(message("c1", "Two"));
    fail(&fx);
    fx.start_user_turn("c1", "t4", "third", RuntimeKind::Pi);
    fx.send(message("c1", "Three"));
    cx.run_until_parked();
    let failed = "notice: EVY couldn't finish this reply: the model stopped.";
    let ended = [
        "me: hi",
        "evy[Pi]: hello",
        "me: first",
        "streaming: One",
        failed,
        "me: second",
        "streaming: Two",
        failed,
    ];
    let with = |last: [&'static str; 2]| [&ended[..], &last[..]].concat();
    assert_eq!(
        summary(&rows(&app, cx)),
        with(["me: third", "streaming: Three"])
    );

    // They keep their place once the next reply is saved, and when I write again.
    let reply = "Three.";
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t4",
        "third",
        reply,
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(finished("c1", "t4"));
    fx.set_snapshot(idle);
    cx.run_until_parked();
    let saved = with(["me: third", "evy[Pi]: Three."]);
    assert_eq!(summary(&rows(&app, cx)), saved);
    cx.simulate_input("fourth");
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in("c1"), ["fourth"]);
    assert_eq!(summary(&rows(&app, cx)), saved);

    // They are not saved: they go once I look elsewhere.
    click(cx, "conversation-c2");
    click(cx, "conversation-c1");
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: hi", "evy[Pi]: hello", "me: third", "evy[Pi]: Three."]
    );
}

#[gpui::test]
fn a_reply_that_failed_out_of_sight_is_there_when_i_look(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c2", "Groceries", 500);
    replying_in_ferry_plans(&fx, cx);
    click(cx, "conversation-c2");
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "the model stopped.".into(),
        cancelled: false,
        said: false,
        returned: None,
    });
    fx.start_user_turn("c2", "t3", "milk", RuntimeKind::Pi);
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), ["me: milk", "streaming: "]);

    click(cx, "conversation-c1");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: first",
            "streaming: One",
            "notice: EVY couldn't finish this reply: the model stopped.",
        ]
    );
}

#[gpui::test]
fn a_new_chat_stays_listed_until_it_is_saved(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    click(cx, "new-chat");
    let chat = fx.send_in_new_chat(cx, "plan my week");
    let row = format!("conversation-{chat}");
    fx.set_snapshot(|s| s.waiting = vec![waiting("m1", &chat, "plan my week")]);
    cx.run_until_parked();
    assert!(has(cx, &row));

    fx.set_snapshot(busy_in(&chat));
    fx.set_snapshot(|s| s.waiting.clear());
    cx.run_until_parked();
    assert!(has(cx, &row), "its first turn runs");

    // The turn is saved, and the list that has it is still being read.
    fx.history.hold();
    add_conversation(&fx.store, me(), &chat, "Plan my week", 3_000);
    fx.set_snapshot(idle);
    cx.run_until_parked();
    assert!(has(cx, &row), "its turn ended");
    fx.history.resume();
    cx.run_until_parked();
    assert!(has(cx, &row), "it is saved");

    // A chat whose only turn failed is not saved.
    fx.set_snapshot(busy_in("other"));
    cx.run_until_parked();
    assert!(has(cx, "conversation-other"));
    fx.set_snapshot(idle);
    cx.run_until_parked();
    assert!(!has(cx, "conversation-other"));
}

/// The snapshot may come first: the message left the line, and no event says yet that its turn
/// started.
#[gpui::test]
fn a_message_that_is_about_to_run_stays_in_the_chat(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let second = waiting("m1", "c1", "second");
    fx.set_snapshot(|s| s.waiting = vec![second.clone()]);
    cx.run_until_parked();
    fx.send(finished("c1", "t2"));
    fx.set_snapshot(|s| {
        s.waiting.clear();
        let turn = s.active_turn.as_mut().unwrap();
        (turn.message_id, turn.user_text) = (Some("m1".into()), "second".into());
    });
    cx.run_until_parked();
    let last = |cx: &mut VisualTestContext| summary(&rows(&app, cx)).split_off(2);
    assert_eq!(last(cx), ["me: second"]);
    fx.start_turn_of(&second, "t3", RuntimeKind::Pi);
    cx.run_until_parked();
    assert_eq!(last(cx), ["me: second", "streaming: "]);
}

/// An event can be ahead of the snapshots by a whole turn.
#[gpui::test]
fn a_message_shows_once_while_the_snapshots_are_behind(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    replying_in_ferry_plans(&fx, cx);
    let last = |cx: &mut VisualTestContext| summary(&rows(&app, cx)).split_off(2);
    let second = waiting("m1", "c1", "second");
    fx.send(finished("c1", "t2"));
    fx.start_turn_of(&second, "t3", RuntimeKind::Pi);
    cx.run_until_parked();
    // A snapshot from before the message, then the one of its turn.
    fx.set_snapshot(idle);
    cx.run_until_parked();
    fx.set_snapshot(busy_in("c1"));
    fx.set_snapshot(|s| {
        let turn = s.active_turn.as_mut().unwrap();
        (turn.message_id, turn.user_text) = (Some("m1".into()), "second".into());
    });
    cx.run_until_parked();
    assert_eq!(last(cx), ["me: second", "streaming: "]);

    let reply = "Two";
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t3",
        "second",
        reply,
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(finished("c1", "t3"));
    cx.run_until_parked();
    fx.set_snapshot(|s| s.waiting = vec![waiting("m2", "c1", "third")]);
    cx.run_until_parked();
    let saved = ["me: second", "evy[Pi]: Two", "queued: third"];
    assert_eq!(last(cx), saved);

    // Once a snapshot is without it, its id is forgotten.
    fx.set_snapshot(idle);
    cx.run_until_parked();
    fx.set_snapshot(|s| s.waiting.push(second));
    cx.run_until_parked();
    assert_eq!(last(cx), [&saved[..], &["queued: second"]].concat());
}

/// EVY stopped the task because it could not read what I asked for: all of it is back in the box,
/// before what I typed since.
#[gpui::test]
fn the_text_of_a_stopped_task_returns_to_the_box(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let chat = fx.send_in_new_chat(cx, "book it");
    fx.start_user_turn(&chat, "t1", "book it", RuntimeKind::Pi);
    cx.run_until_parked();
    cx.simulate_input("and this");
    let failed = |returned: Option<String>| Event::TurnFailed {
        conversation_id: chat.clone(),
        error: "EVY stopped the task.".into(),
        cancelled: false,
        said: false,
        returned,
    };
    fx.send(failed(Some("book it".into())));
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "book it\nand this");
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: book it",
            "notice: EVY couldn't finish this reply: EVY stopped the task."
        ]
    );
    fx.send(failed(None));
    cx.run_until_parked();
    assert_eq!(composer_text(&app, cx), "book it\nand this");
}
