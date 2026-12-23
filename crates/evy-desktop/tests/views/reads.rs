//! What the sidebar and the open chat read from history, and replies that come late, stale or not at
//! all.

use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::{AppView, ShutdownState};
use evy_desktop::chat_view::Row;
use evy_host::api::{Command, Event, RuntimeState};
use gpui::{Entity, TestAppContext, VisualTestContext};

use crate::fixture::{me, peer};
use crate::harness::{
    Harness, add_conversation, add_turn, click, composer_text, finished, message, open_app,
    open_app_holding_history, open_conversation, open_ferry_plans, ready_snapshot, rows, summary,
};
use crate::history_support::Asked;

fn chat<R>(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&evy_desktop::chat_view::ChatView) -> R,
) -> R {
    app.read_with(cx, |a, cx| f(a.chat().read(cx)))
}

#[gpui::test]
fn a_peer_rename_relabels_the_open_chat_without_rereading_it(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t1",
        "from b",
        "answered on B",
        RuntimeKind::Hermes,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    let before = vec!["me: from b", "evy[Hermes from B]: answered on B"];
    assert_eq!(summary(&rows(&app, cx)), before);

    // A turn lands in the store without a StoreChanged: only a reread would show it.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "t2",
        "unseen",
        "not reread",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.set_snapshot(|s| {
        s.peers[0].records_sent += 1;
        s.peers[0].last_error = Some("timed out".into());
    });
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), before);

    fx.set_snapshot(|s| s.peers[0].name = Some("Laptop".into()));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: from b", "evy[Hermes from Laptop]: answered on B"]
    );
}

#[gpui::test]
fn new_chat_clears_the_selection(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "First", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "q",
        "a",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    assert_eq!(rows(&app, cx).len(), 2);

    click(cx, "new-chat");
    assert_eq!(open_conversation(&app, cx), None);
    assert!(rows(&app, cx).is_empty());
    app.read_with(cx, |a, cx| {
        assert_eq!(a.sidebar().read(cx).selected(), None);
        assert_eq!(a.chat().read(cx).title().as_ref(), "New chat");
    });
}

#[gpui::test]
fn the_window_asks_for_the_chat_list_before_the_runtime_is_ready(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "checking the Pi install…".into(),
    };
    let (app, cx, fx) = open_app_holding_history(cx, preparing);
    assert_eq!(fx.history.held(), vec![Asked::List]);
    assert_eq!(open_conversation(&app, cx), None);
    cx.simulate_input("draft");
    assert_eq!(composer_text(&app, cx), "draft");
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    assert_eq!(fx.history.release(), Asked::List);
    cx.run_until_parked();
    app.read_with(cx, |a, cx| {
        let sidebar = a.sidebar().read(cx);
        assert_eq!(sidebar.conversations().len(), 1);
        assert_eq!(
            sidebar.selected(),
            None,
            "a list reply never selects a chat"
        );
    });
    assert_eq!(fx.history.take_asked(), vec![Asked::List]);
}

#[gpui::test]
fn store_changed_refreshes_the_sidebar(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let titles = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| {
            a.sidebar()
                .read(cx)
                .conversations()
                .iter()
                .map(|c| c.title.clone())
                .collect::<Vec<_>>()
        })
    };
    assert!(titles(&app, cx).is_empty());
    add_conversation(&fx.store, me(), "c1", "Older", 1_000);
    add_conversation(&fx.store, peer(), "c2", "Synced from B", 5_000);
    assert!(titles(&app, cx).is_empty());
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(titles(&app, cx), vec!["Synced from B", "Older"]);
}

fn title(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    chat(app, cx, |c| c.title().to_string())
}

fn load_error(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<String> {
    chat(app, cx, |c| c.load_error().map(str::to_string))
}

fn has_pending(app: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    chat(app, cx, evy_desktop::chat_view::ChatView::has_pending)
}

fn open(id: &str) -> Asked {
    Asked::Open(id.into())
}

fn seed_two_chats(fx: &Harness, cx: &mut VisualTestContext) {
    add_conversation(&fx.store, me(), "a", "Alpha", 1_000);
    add_turn(
        &fx.store,
        me(),
        "a",
        "ta",
        "qa",
        "ra",
        RuntimeKind::Pi,
        2_000,
    );
    add_conversation(&fx.store, me(), "b", "Beta", 3_000);
    add_turn(
        &fx.store,
        me(),
        "b",
        "tb",
        "qb",
        "rb",
        RuntimeKind::Pi,
        4_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
}

fn a_stale_reply_for_a_never_reaches_b(cx: &mut TestAppContext, fail: bool) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    click(cx, "conversation-a");
    assert_eq!(fx.history.held(), vec![open("a")]);
    click(cx, "conversation-b");
    // One read in flight: B waits for A's.
    assert_eq!(fx.history.held(), vec![open("a")]);
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    assert!(rows(&app, cx).is_empty());

    if fail {
        fx.history.fail("Couldn't read Alpha.");
    } else {
        fx.history.release();
    }
    cx.run_until_parked();
    assert!(rows(&app, cx).is_empty(), "A's turns never reach B");
    assert_ne!(title(&app, cx), "Alpha");
    assert_eq!(load_error(&app, cx), None, "A's error never reaches B");
    assert_eq!(fx.history.held(), vec![open("b")]);

    fx.history.release();
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert_eq!(title(&app, cx), "Beta");
    assert_eq!(load_error(&app, cx), None);
    assert_eq!(fx.history.take_asked(), vec![open("a"), open("b")]);
    assert!(fx.history.held().is_empty());
}

#[gpui::test]
fn a_stale_successful_read_of_a_never_reaches_b(cx: &mut TestAppContext) {
    a_stale_reply_for_a_never_reaches_b(cx, false);
}

#[gpui::test]
fn a_stale_failed_read_of_a_never_reaches_b(cx: &mut TestAppContext) {
    a_stale_reply_for_a_never_reaches_b(cx, true);
}

#[gpui::test]
fn a_finish_before_a_stale_read_keeps_the_pair_until_a_fresh_read(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    cx.simulate_input("two?");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.history.hold();
    fx.start_user_turn("c1", "t2", "two?", RuntimeKind::Pi);
    fx.send(message("c1", "Answer two"));
    fx.send(finished("c1", "t2"));
    cx.run_until_parked();

    // The read asked at the start answers from before the commit.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: two?",
            "evy[Pi]: Answer two"
        ]
    );
    assert!(has_pending(&app, cx));

    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "two?",
        "Answer two.",
        RuntimeKind::Pi,
        3_000,
    );
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: two?",
            "evy[Pi]: Answer two."
        ]
    );
    assert!(!has_pending(&app, cx));
}

#[gpui::test]
fn a_scheduled_run_filtered_from_history_retires_its_pending_pair(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    fx.scheduled_start("c1", "ts-a", "daily summary");
    fx.send(message("c1", "Summary from A"));
    fx.send(finished("c1", "ts-a"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    let pending = [
        "me: hi",
        "evy[Pi]: hello",
        "me: daily summary",
        "evy[Pi]: Summary from A",
    ];
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));
    assert!(
        rows(&app, cx).iter().any(|r| matches!(
            r,
            Row::Mine {
                scheduled: true,
                ..
            }
        )),
        "shown as the scheduled prompt it is"
    );

    // A read from before the finish cannot retire it.
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), pending);
    assert!(has_pending(&app, cx));

    // The peer's run of the same occurrence won.
    add_turn(
        &fx.store,
        peer(),
        "c1",
        "ts-b",
        "daily summary",
        "Summary from B",
        RuntimeKind::Hermes,
        3_000,
    );
    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert!(!has_pending(&app, cx));
    assert_eq!(
        summary(&rows(&app, cx)),
        [
            "me: hi",
            "evy[Pi]: hello",
            "me: daily summary",
            "evy[Hermes from B]: Summary from B"
        ],
        "my losing run is not made up into history"
    );
}

#[gpui::test]
fn a_failed_refresh_keeps_the_rows_and_the_next_read_clears_the_error(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.history.take_asked();

    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.release_first(&Asked::List);
    fx.history
        .fail_first(&open("c1"), "Couldn't read this chat.");
    cx.run_until_parked();
    let before = ["me: hi", "evy[Pi]: hello"];
    assert_eq!(summary(&rows(&app, cx)), before, "the rows I had stay");
    assert_eq!(title(&app, cx), "Ferry plans");
    assert_eq!(
        load_error(&app, cx).as_deref(),
        Some("Couldn't read this chat.")
    );
    assert!(fx.history.held().is_empty(), "no automatic retry");

    add_turn(
        &fx.store,
        me(),
        "c1",
        "t2",
        "q2",
        "a2",
        RuntimeKind::Pi,
        3_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    fx.history.resume();
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: hi", "evy[Pi]: hello", "me: q2", "evy[Pi]: a2"]
    );
    assert_eq!(load_error(&app, cx), None);
}

#[gpui::test]
fn a_failed_partial_outlives_refreshes_and_late_replies(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    cx.simulate_input("retry");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("c1", "t2", "retry", RuntimeKind::Pi);
    fx.send(message("c1", "Half"));
    fx.send(Event::TurnFailed {
        conversation_id: "c1".into(),
        error: "the model stopped.".into(),
        cancelled: false,
    });
    cx.run_until_parked();
    let failed = [
        "me: hi",
        "evy[Pi]: hello",
        "me: retry",
        "streaming: Half",
        "notice: EVY couldn't finish this reply: the model stopped.",
    ];
    assert_eq!(summary(&rows(&app, cx)), failed);

    fx.history.release_first(&open("c1"));
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), failed);
    fx.history.resume();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert_eq!(summary(&rows(&app, cx)), failed);
}

#[gpui::test]
fn leaving_a_reply_reads_only_the_chat_on_screen(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    seed_two_chats(&fx, cx);
    click(cx, "conversation-a");
    cx.simulate_input("plan");
    cx.simulate_keystrokes("enter");
    fx.commands();
    fx.start_user_turn("a", "ta2", "plan", RuntimeKind::Pi);
    fx.send(message("a", "Monday"));
    cx.run_until_parked();
    fx.history.take_asked();

    click(cx, "conversation-b");
    assert_eq!(fx.history.take_asked(), vec![open("b")]);

    add_turn(
        &fx.store,
        me(),
        "a",
        "ta2",
        "plan",
        "Monday: gym",
        RuntimeKind::Pi,
        5_000,
    );
    fx.send(finished("a", "ta2"));
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("b"));
    assert_eq!(summary(&rows(&app, cx)), ["me: qb", "evy[Pi]: rb"]);
    assert_eq!(fx.history.take_asked(), vec![Asked::List, open("b")]);
}

#[gpui::test]
fn a_held_read_never_blocks_typing_or_quit(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.history.hold();
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    assert!(fx.history.held().contains(&open("c1")));

    cx.simulate_input("draft");
    assert_eq!(composer_text(&app, cx), "draft");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        fx.commands(),
        vec![Command::SendPrompt {
            conversation_id: Some("c1".into()),
            text: "draft".into()
        }]
    );
    fx.start_user_turn("c1", "t2", "draft", RuntimeKind::Pi);
    fx.send(message("c1", "Sure"));
    cx.run_until_parked();
    assert_eq!(
        summary(&rows(&app, cx)),
        ["me: hi", "evy[Pi]: hello", "me: draft", "streaming: Sure"]
    );

    cx.simulate_keystrokes("secondary-q");
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    fx.done.take().unwrap().send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    assert!(
        !fx.history.held().is_empty(),
        "quit never waited for the read"
    );
}
