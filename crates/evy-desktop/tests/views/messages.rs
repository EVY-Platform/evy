//! What EVY says and asks in a chat.

use evy_contracts::messages::{
    EvyMessage, FIRST_START, MessageButton, MessageKind, STOP_FIX, SettingsPage,
};
use evy_contracts::parts::{Blocked, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Event};
use evy_host::fresh::now_ms;
use gpui::{TestAppContext, VisualTestContext};

use crate::fixture::me;
use crate::harness::{
    Harness, add_conversation, add_turn, click, disabled, finished, has, label, message, open_app,
    open_conversation, open_ferry_plans, ready_snapshot, rows, summary,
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

/// A question in the chat `chat`, with the buttons "Yes" and "No".
fn question(chat: &str) -> EvyMessage {
    EvyMessage {
        id: "q".to_owned(),
        revision: 3,
        kind: MessageKind::MissedRun,
        buttons: vec![
            MessageButton::answer("yes", "Yes"),
            MessageButton::answer("no", "No"),
        ],
        open: true,
        ..notice(chat, "Shall I?", 3_000)
    }
}

/// The press of the button `choice` of [`question`].
fn answered(choice: &str) -> Command {
    Command::AnswerMessage {
        message: "q".to_owned(),
        revision: 3,
        choice: choice.to_owned(),
    }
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
    for (text, at) in [("between", 3_000), ("after", 5_000)] {
        fx.store.save_message(&notice("c1", text, at)).unwrap();
    }
    open_ferry_plans(&fx, cx);
    let saved = [
        "me: hi",
        "evy[Pi]: hello",
        "message: between",
        "me: and",
        "evy[Pi]: then",
        "message: after",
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
    live[7] = "streaming: One two";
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

#[gpui::test]
fn a_button_sends_the_message_and_the_choice(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    say(&fx, cx, &question("c1"));
    assert_eq!(label(cx, "message-q-yes").as_deref(), Some("Yes"));
    for choice in ["yes", "no"] {
        click(cx, &format!("message-q-{choice}"));
        assert_eq!(fx.commands(), [answered(choice)]);
    }
    // Nothing takes an answer once EVY is gone.
    let Harness { events, store, .. } = fx;
    drop(events);
    cx.run_until_parked();
    assert!(disabled(cx, "message-q-yes"));
    drop(store);
}

#[gpui::test]
fn a_closed_message_shows_no_button(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let mut said = question("c1");
    said.progress = Some("Looking".to_owned());
    say(&fx, cx, &said);
    assert!(has(cx, "message-q-yes") && has(cx, "message-q-progress"));
    said.open = false;
    said.progress = None;
    say(&fx, cx, &said);
    assert!(!has(cx, "message-q-yes") && !has(cx, "message-q-no"));
    assert!(!has(cx, "message-q-progress"));
    assert_eq!(summary(&rows(&app, cx))[2..], ["message: Shall I?"]);
}

#[gpui::test]
fn a_button_that_opens_settings_sends_no_answer(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let mut said = question("c1");
    said.buttons[1].opens = Some(SettingsPage::Tools);
    say(&fx, cx, &said);
    for _ in 0..2 {
        click(cx, "message-q-no");
        assert!(
            app.read_with(cx, |app, _| app.tools_open()),
            "it stays open"
        );
    }
    assert_eq!(fx.commands(), []);
}

#[gpui::test]
fn copy_the_details_copies_the_raw_error(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let mut said = question("c1");
    say(&fx, cx, &said);
    assert!(!has(cx, "message-q-copy"), "there is nothing to copy");
    said.details = Some("exit 1:\n  no space left on device".to_owned());
    say(&fx, cx, &said);
    let copy = &REPAIR_TEXT.messages.copy_details;
    assert_eq!(label(cx, "message-q-copy").as_ref(), Some(copy));
    click(cx, "message-q-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, said.details);
    assert_eq!(fx.commands(), []);
}

#[gpui::test]
fn change_the_model_opens_the_form_that_does_it(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let label = &REPAIR_TEXT.fix.change_model;
    let mut said = question("c1");
    said.buttons
        .push(MessageButton::open(SettingsPage::Model, label));
    say(&fx, cx, &said);
    click(cx, "message-q-model");
    assert!(app.read_with(cx, |app, _| app.tools_open()));
    assert!(has(cx, "model-form"));
    let asks = |command: &Command| matches!(command, Command::ListModels { .. });
    assert!(fx.commands().iter().all(asks), "it answers nothing");
}

/// And of no other chat: the list says where it is.
#[gpui::test]
fn the_missed_run_question_is_a_message_in_its_schedules_conversation(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "quiz", "Geography quiz", 2_000);
    open_ferry_plans(&fx, cx);
    let missed = question("quiz");
    say(&fx, cx, &missed);
    fx.set_snapshot(|s| s.messages = vec![missed.clone()]);
    cx.run_until_parked();
    assert!(!has(cx, "message-q"));
    assert!(has(cx, "asks-quiz") && !has(cx, "asks-c1"));
    click(cx, "conversation-quiz");
    assert_eq!(summary(&rows(&app, cx)), ["message: Shall I?"]);
    click(cx, "message-q-yes");
    assert_eq!(fx.commands(), [answered("yes")]);

    fx.set_snapshot(|s| s.messages.clear());
    let closed = EvyMessage {
        open: false,
        ..missed
    };
    say(&fx, cx, &closed);
    assert!(!has(cx, "asks-quiz") && !has(cx, "message-q-yes"));
}

/// The message of a fix in the chat `chat`, which EVY shows and has in its snapshot.
fn show_fix(fx: &Harness, cx: &mut VisualTestContext, fix: &EvyMessage) {
    fx.set_snapshot(|s| {
        s.messages = vec![fix.clone()];
        s.blocked = Some(Blocked::Failed { parts: Vec::new() });
    });
    say(fx, cx, fix);
}

fn fix(progress: Option<&str>, button: MessageButton) -> EvyMessage {
    EvyMessage {
        kind: MessageKind::Fix,
        progress: progress.map(str::to_owned),
        buttons: vec![button],
        ..question("c1")
    }
}

#[gpui::test]
fn a_fix_shows_its_progress_and_stop(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let stop = MessageButton::answer(STOP_FIX, &REPAIR_TEXT.fix.stop);
    let mut said = fix(Some("Installing Ollama: 42%\nInstalling Pi…"), stop);
    show_fix(&fx, cx, &said);
    assert!(has(cx, "message-q-progress"));
    // The header says it in every chat, and stops it too.
    let line = "Installing Ollama: 42% · Installing Pi…";
    assert_eq!(label(cx, "status-line").as_deref(), Some(line));
    for button in ["message-q-stop", "stop-fix"] {
        assert_eq!(label(cx, button).as_deref(), Some("Stop"));
        click(cx, button);
        assert_eq!(fx.commands(), [answered(STOP_FIX)]);
    }
    click(cx, "new-chat");
    assert!(!has(cx, "message-q") && has(cx, "stop-fix"));

    // It is ending: there is nothing to press.
    said.progress = Some(REPAIR_TEXT.fix.stopping.clone());
    said.buttons.clear();
    show_fix(&fx, cx, &said);
    let line = label(cx, "status-line");
    assert_eq!(line.as_ref(), Some(&REPAIR_TEXT.fix.stopping));
    assert!(!has(cx, "stop-fix"));
}

#[gpui::test]
fn an_install_is_named_in_the_header_with_stop(cx: &mut TestAppContext) {
    let mut first = ready_snapshot();
    first.installing = Some("installing Hermes: installing dependencies".into());
    let parts = Vec::new();
    first.blocked = Some(Blocked::GettingReady { parts });
    let (_app, cx, mut fx) = open_app(cx, first);
    let line = label(cx, "status-line");
    let says = "Installing Hermes: installing dependencies";
    assert_eq!(line.as_deref(), Some(says));
    assert_eq!(label(cx, "stop-fix").as_deref(), Some("Stop"));
    click(cx, "stop-fix");
    assert_eq!(fx.commands(), [Command::StopInstall]);
    fx.set_snapshot(|s| s.installing = None);
    cx.run_until_parked();
    assert!(!has(cx, "stop-fix"));
}

#[gpui::test]
fn a_stopped_fix_shows_one_button(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    let held = &REPAIR_TEXT.fix.held.stopped;
    show_fix(
        &fx,
        cx,
        &fix(None, MessageButton::answer("go_on", &held.button)),
    );
    assert!(!has(cx, "message-q-stop") && !has(cx, "stop-fix"));
    assert!(!has(cx, "message-q-progress"));
    let button = label(cx, "message-q-go_on");
    assert_eq!(button.as_ref(), Some(&held.button));
    click(cx, "message-q-go_on");
    assert_eq!(fx.commands(), [answered("go_on")]);
}

/// The message about all that EVY installs, which is at it.
fn first_start() -> EvyMessage {
    EvyMessage {
        kind: MessageKind::Fix,
        subject: FIRST_START.to_owned(),
        progress: Some("Installing Ollama…\nInstalling Pi…".to_owned()),
        open: true,
        ..notice("setup", "EVY is installing", now_ms())
    }
}

#[gpui::test]
fn the_chat_of_the_first_start_opens_by_itself_once(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    say(&fx, cx, &notice("other", "something else", now_ms()));
    assert_eq!(open_conversation(&app, cx), None);
    let mut said = first_start();
    say(&fx, cx, &said);
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("setup"));
    assert_eq!(summary(&rows(&app, cx)), ["message: EVY is installing"]);

    click(cx, "new-chat");
    said.revision += 1;
    say(&fx, cx, &said);
    assert_eq!(open_conversation(&app, cx), None);
}

#[gpui::test]
fn the_chat_of_the_first_start_does_not_take_the_place_of_what_i_do(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("hello");
    say(&fx, cx, &first_start());
    assert_eq!(open_conversation(&app, cx), None);
}
