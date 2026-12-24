//! The question EVY asks above the composer, and how it is answered.

use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::AppView;
use evy_desktop::chat_view::{ApprovalPrompt, choice_id};
use evy_desktop::settings::desktop;
use evy_host::api::{
    ApprovalChoice, ApprovalFact, ApprovalKey, ApprovalKind, ApprovalRisk, ApprovalView, Command,
    Event, OwnerDecision, RuntimeState,
};
use evy_host::fresh::now_ms;
use gpui::{Entity, TestAppContext, VisualTestContext, Window, point, px};
use gpui_kit::test::TestWindowExt as _;
use tokio::sync::mpsc;

use crate::fixture::{FX, ap};
use crate::harness::{
    Harness, busy_in, click, composer_text, disabled, element_bounds, has, label, open_app,
    open_conversation, ready_snapshot, replying_in_trip, rows, summary,
};

fn key(name: &str) -> ApprovalKey {
    ApprovalKey(name.into())
}

fn question(request: &str, conversation: &str) -> ApprovalView {
    let a = ap();
    ApprovalView {
        request: key(request),
        conversation_id: conversation.into(),
        runtime: RuntimeKind::Pi,
        scheduled: false,
        kind: ApprovalKind::Action,
        risk: ApprovalRisk::Medium,
        category: a.category.clone(),
        remembers: Some(a.remembers.clone()),
        question: a.question.clone(),
        explanation: a.explanation.clone(),
        effect: a
            .effect
            .iter()
            .map(|f| ApprovalFact {
                label: f.label.clone(),
                value: f.value.clone(),
            })
            .collect(),
        details: a.details.clone(),
        details_clipped: false,
        choices: a
            .choices
            .iter()
            .map(|c| ApprovalChoice {
                decision: c.decision,
                label: c.label.clone(),
            })
            .collect(),
        expires_at_ms: now_ms() + a.timeout_ms,
    }
}

fn prompt(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<ApprovalPrompt> {
    app.read_with(cx, |app, cx| app.chat().read(cx).approval_prompt())
}

fn arm(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(desktop().chat.approval.arm_delay);
    cx.run_until_parked();
}

fn visible(cx: &mut VisualTestContext, id: &str) -> bool {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).visible()
    })
}

fn scroll_down(cx: &mut VisualTestContext, id: &str) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        let delta = gpui::ScrollDelta::Pixels(point(gpui::Pixels::ZERO, px(FX.debug_scroll.y)));
        window.scroll(id, delta, cx);
    });
    cx.run_until_parked();
}

fn choice(request: &str, decision: OwnerDecision) -> String {
    choice_id(&key(request), decision)
}

fn resolve(request: &str, decision: OwnerDecision) -> Command {
    Command::ResolvePermission {
        request: key(request),
        decision,
    }
}

fn ask(fx: &Harness, questions: Vec<ApprovalView>) {
    fx.set_snapshot(move |s| s.pending_approvals = questions);
}

#[gpui::test]
fn approval_after_turn_events_shows_the_exact_effect_above_the_composer(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();

    let shown = prompt(&app, cx).expect("the question is on screen");
    assert_eq!(shown.asked.request, key("q1"));
    assert_eq!(shown.asked.question, a.question);
    assert_eq!(shown.asked.explanation, a.explanation);
    assert_eq!(
        shown.asked.facts,
        a.effect
            .iter()
            .map(|f| (f.label.clone(), f.value.clone()))
            .collect::<Vec<_>>()
    );
    assert!(
        shown.asked.covers.contains(&a.remembers),
        "{}",
        shown.asked.covers
    );
    assert_eq!(shown.asked.subject, format!("{} action", a.category));
    assert_eq!(
        shown.asked.choices,
        a.choices
            .iter()
            .map(|c| (c.decision, c.label.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(shown.more, 0);
    assert!(!shown.asked.scheduled && !shown.expired && shown.answered.is_none());
    assert!(shown.remaining.ends_with("left"), "{}", shown.remaining);
    assert!(!shown.details_open);
    assert!(!has(cx, "approval-details"));
    click(cx, "approval-details-toggle");
    assert!(has(cx, "approval-details"));

    let card = element_bounds(cx, "approval");
    let composer = element_bounds(cx, "composer");
    assert!(
        card.bottom() <= composer.top(),
        "{card:?} above {composer:?}"
    );
    assert!(has(cx, "stop"));
    assert_eq!(
        summary(&rows(&app, cx)),
        vec![format!("me: {}", a.prompt), "streaming: ".to_string()]
    );

    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
}

#[gpui::test]
fn approval_arriving_before_the_turn_starts_opens_with_its_new_chat(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_input("email Alice");
    cx.simulate_keystrokes("enter");
    fx.commands();
    // The question and the busy snapshot overtake `TurnStarted`.
    fx.set_snapshot(busy_in("new1"));
    ask(&fx, vec![question("q1", "new1")]);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx), None);
    assert_eq!(prompt(&app, cx), None);
    let elsewhere = app.read_with(cx, |a, cx| {
        a.chat().read(cx).asking_elsewhere().map(str::to_string)
    });
    assert_eq!(elsewhere.as_deref(), Some("new1"));

    fx.start_user_turn("new1", "t-new1", "email Alice", RuntimeKind::Pi);
    cx.run_until_parked();
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("new1"));
    assert_eq!(
        prompt(&app, cx).map(|p| p.asked.request.clone()),
        Some(key("q1"))
    );
    assert!(has(cx, "stop"));
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_for_a_hidden_chat_is_announced_in_the_background_link(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    click(cx, &format!("conversation-{}", a.other_conversation));
    let mut scheduled = question("q1", &a.conversation);
    scheduled.scheduled = true;
    ask(&fx, vec![scheduled]);
    cx.run_until_parked();

    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
    assert_eq!(label(cx, "show-reply").as_deref(), Some("Answer EVY"));

    click(cx, "show-reply");
    assert_eq!(
        open_conversation(&app, cx).as_deref(),
        Some(a.conversation.as_str())
    );
    let shown = prompt(&app, cx).expect("shown once its chat is open");
    assert!(shown.asked.scheduled, "a schedule started this work");
    assert!(!has(cx, "show-reply"));
}

#[gpui::test]
fn approval_shows_the_oldest_of_several_questions_with_a_count(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut second = question("q2", &a.conversation);
    second.question = a.second_question.clone();
    let mut third = question("q3", &a.conversation);
    third.question = a.third_question.clone();
    ask(
        &fx,
        vec![
            question("q1", &a.conversation),
            second.clone(),
            third.clone(),
        ],
    );
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!((shown.asked.request.clone(), shown.more), (key("q1"), 2));

    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
    ask(&fx, vec![second, third]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(
        (
            shown.asked.request.clone(),
            shown.asked.question.as_str(),
            shown.more
        ),
        (key("q2"), a.second_question.as_str(), 1)
    );
    assert_eq!(shown.answered, None);
    click(cx, &choice("q2", OwnerDecision::Approve));
    assert!(fx.commands().is_empty(), "not armed yet");
    arm(cx);
    click(cx, &choice("q2", OwnerDecision::Remember));
    assert_eq!(fx.commands(), vec![resolve("q2", OwnerDecision::Remember)]);
}

#[gpui::test]
fn approval_repeat_clicks_send_one_answer_until_a_snapshot_resolves_it(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    let approve = choice("q1", OwnerDecision::Approve);
    assert!(!disabled(cx, &approve));
    click(cx, &approve);
    click(cx, &approve);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Approve)]);
    for decision in [
        OwnerDecision::Approve,
        OwnerDecision::Remember,
        OwnerDecision::Decline,
    ] {
        assert!(disabled(cx, &choice("q1", decision)));
    }
    assert_eq!(
        prompt(&app, cx).unwrap().answered,
        Some(OwnerDecision::Approve)
    );

    // A snapshot that still lists it (the engine has not handled the answer yet) keeps it locked.
    fx.set_snapshot(|s| s.counts.turns += 1);
    cx.run_until_parked();
    click(cx, &approve);
    assert!(fx.commands().is_empty());
    assert!(disabled(cx, &approve));

    ask(&fx, Vec::new());
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
}

#[gpui::test]
fn approval_stop_while_a_question_waits_cancels_the_turn_without_answering(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    assert!(
        reason.is_some_and(|r| r.contains("waiting for my answer")),
        "the composer points at the question"
    );
    click(cx, "stop");
    assert_eq!(fx.commands(), vec![Command::CancelTurn]);

    // Stop cancels the turn and every question it asked.
    ask(&fx, Vec::new());
    fx.send(Event::TurnFailed {
        conversation_id: a.conversation.clone(),
        error: "Stopped.".into(),
        cancelled: true,
    });
    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(fx.commands().is_empty());
}

fn focus(cx: &mut VisualTestContext, id: &str) {
    let target = gpui::SharedString::from(id.to_string());
    for _ in 0..ap().focus_attempts {
        let focused = cx.update(|window, cx| {
            window.render_frame(cx);
            window.find(target.clone()).focused() == Some(true)
        });
        if focused {
            return;
        }
        cx.update(Window::focus_next);
    }
    panic!("keyboard focus never reached {id}");
}

#[gpui::test]
fn approval_replaced_while_its_button_has_focus_cannot_be_answered_by_a_stale_press(
    cx: &mut TestAppContext,
) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    let old = choice("q1", OwnerDecision::Approve);
    focus(cx, &old);
    let old_bounds = element_bounds(cx, &old);

    let mut next = question("q2", &a.conversation);
    next.question = a.second_question.clone();
    ask(&fx, vec![next]);
    cx.run_until_parked();
    let new = choice("q2", OwnerDecision::Approve);
    assert!(!has(cx, &old));
    assert_eq!(
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.find(gpui::SharedString::from(new.clone())).focused()
        }),
        Some(false),
        "focus does not move to the new question's button"
    );
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("space");
    cx.simulate_click(old_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    click(cx, &new);
    assert!(
        fx.commands().is_empty(),
        "nothing answers q2 before it arms"
    );

    arm(cx);
    click(cx, &new);
    assert_eq!(fx.commands(), vec![resolve("q2", OwnerDecision::Approve)]);
}

#[gpui::test]
fn approval_enter_in_the_composer_never_answers(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    cx.simulate_input("yes, send it");
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert_eq!(composer_text(&app, cx), "yes, send it");
    assert_eq!(prompt(&app, cx).unwrap().answered, None);

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.active_turn = None;
    });
    fx.send(Event::TurnFailed {
        conversation_id: a.conversation.clone(),
        error: "x".into(),
        cancelled: true,
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    let sent = fx.commands();
    assert!(
        sent.iter()
            .all(|c| !matches!(c, Command::ResolvePermission { .. })),
        "{sent:?}"
    );
}

#[gpui::test]
fn approval_with_clipped_details_offers_only_decline(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut clipped = question("q1", &a.conversation);
    clipped.details_clipped = true;
    ask(&fx, vec![clipped]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert!(shown.asked.clipped);
    assert_eq!(
        shown
            .asked
            .choices
            .iter()
            .map(|(d, _)| *d)
            .collect::<Vec<_>>(),
        vec![OwnerDecision::Decline]
    );
    assert!(
        shown.asked.covers.contains("can't show"),
        "{}",
        shown.asked.covers
    );
    assert!(!has(cx, &choice("q1", OwnerDecision::Approve)));
    assert!(!has(cx, &choice("q1", OwnerDecision::Remember)));
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_at_high_risk_offers_no_remember_choice(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut risky = question("q1", &a.conversation);
    risky.risk = ApprovalRisk::High;
    ask(&fx, vec![risky]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(
        shown
            .asked
            .choices
            .iter()
            .map(|(d, _)| *d)
            .collect::<Vec<_>>(),
        vec![OwnerDecision::Approve, OwnerDecision::Decline]
    );
    assert!(
        shown.asked.covers.contains("only this action"),
        "{}",
        shown.asked.covers
    );
    assert!(!has(cx, &choice("q1", OwnerDecision::Remember)));
}

#[gpui::test]
fn approval_long_preview_scrolls_and_never_clips_the_buttons(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let mut long = question("q1", &a.conversation);
    long.details = vec![a.long.line.as_str(); a.long.lines].join("\n");
    long.effect[1].value = vec![a.effect[1].value.as_str(); a.long.message_repeats].join(" ");
    ask(&fx, vec![long]);
    cx.run_until_parked();
    // The long message pushes "Show details" down the question's own scroll.
    assert!(!visible(cx, "approval-details-toggle"));
    scroll_down(cx, "approval-body");
    click(cx, "approval-details-toggle");
    assert!(has(cx, "approval-details"));

    let window = cx.update(|window, _| window.viewport_size());
    let card = element_bounds(cx, "approval");
    let chat = element_bounds(cx, "chat");
    let limit = chat.size.height.as_f32() * desktop().chat.approval.max_height_fraction;
    assert!(
        card.size.height.as_f32() <= limit + 1.,
        "the question keeps to its share: {card:?} in {chat:?}"
    );
    let body = element_bounds(cx, "approval-body");
    let details = element_bounds(cx, "approval-details");
    assert!(
        details.bottom() > body.bottom(),
        "the details scroll inside"
    );
    let composer = element_bounds(cx, "composer");
    for decision in [
        OwnerDecision::Approve,
        OwnerDecision::Remember,
        OwnerDecision::Decline,
    ] {
        let button = element_bounds(cx, &choice("q1", decision));
        assert!(
            button.top() >= body.bottom() - px(1.)
                && button.bottom() <= composer.top()
                && button.bottom() <= window.height
                && button.right() <= window.width,
            "{decision:?} button {button:?} must stay visible below {body:?}"
        );
    }
    arm(cx);
    click(cx, &choice("q1", OwnerDecision::Decline));
    assert_eq!(fx.commands(), vec![resolve("q1", OwnerDecision::Decline)]);
}

#[gpui::test]
fn approval_escapes_control_characters_visibly(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    let c = &a.control;
    let mut tricky = question("q1", &a.conversation);
    tricky.question = c.question.clone();
    tricky.effect[0].value = c.value.clone();
    tricky.details = c.details.clone();
    ask(&fx, vec![tricky]);
    cx.run_until_parked();
    let shown = prompt(&app, cx).unwrap();
    assert_eq!(shown.asked.question, c.question_shown);
    assert_eq!(shown.asked.facts[0].1, c.value_shown);
    assert_eq!(
        shown.asked.details.as_deref(),
        Some(c.details_shown.as_str())
    );
    for text in [&shown.asked.question, &shown.asked.facts[0].1] {
        assert!(!text.chars().any(char::is_control), "{text:?}");
    }
}

#[gpui::test]
fn approval_delivery_failure_is_shown_without_a_retry(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    drop(std::mem::replace(
        &mut fx.commands,
        mpsc::unbounded_channel().1,
    ));
    click(cx, &choice("q1", OwnerDecision::Approve));
    let shown = prompt(&app, cx).unwrap();
    assert!(shown.undelivered);
    assert_eq!(shown.answered, Some(OwnerDecision::Approve));
    assert!(has(cx, "approval-status"));
    for decision in [OwnerDecision::Approve, OwnerDecision::Decline] {
        assert!(disabled(cx, &choice("q1", decision)));
    }
    click(cx, &choice("q1", OwnerDecision::Approve));
    assert!(prompt(&app, cx).unwrap().undelivered);
}

#[gpui::test]
fn approval_clears_when_the_engine_stops(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    assert!(prompt(&app, cx).is_some());
    fx.events = mpsc::unbounded_channel().0;
    cx.run_until_parked();
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
}

#[gpui::test]
fn approval_clears_when_the_window_closes(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let a = ap();
    ask(&fx, vec![question("q1", &a.conversation)]);
    cx.run_until_parked();
    arm(cx);
    assert!(!cx.simulate_close());
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(prompt(&app, cx), None);
    assert!(!has(cx, "approval"));
    drop(fx.done.take());
}
