//! What the window says and offers for the engine's state: runtime switches, readiness and the
//! classifier.

use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus, REPAIR_TEXT, StandIn};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_desktop::app_view::AppView;
use evy_desktop::settings::desktop;
use evy_host::api::model::ModelState;
use evy_host::api::{Command, OtherModel, RuntimeState, SwitchStatus, SwitchStep, TurnStage};
use gpui::{Entity, TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt;

use crate::fixture::FX;
use crate::harness::{
    Harness, busy_in, click, composer_text, disabled, has, label, open_app, open_ferry_plans,
    ready_snapshot,
};

#[gpui::test]
fn clicking_hermes_sends_switch_runtime(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    click(cx, "runtime-pi");
    assert!(fx.commands().is_empty());
    click(cx, "runtime-hermes");
    assert_eq!(
        fx.commands(),
        vec![Command::SwitchRuntime(RuntimeKind::Hermes)]
    );
}

/// The `hint` of the element `over`, once I have held the pointer over it.
fn hint(cx: &mut VisualTestContext, over: &'static str, hint: &str) -> Option<String> {
    cx.update(|window, cx| window.hover("chat-header", cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.hover(over, cx));
    cx.executor().advance_clock(desktop().chat.hint_delay);
    cx.run_until_parked();
    cx.update(TestWindowExt::render_frame);
    has(cx, hint).then(|| label(cx, hint))?
}

#[gpui::test]
fn the_switcher_is_locked_with_the_reason_and_not_by_a_failed_part(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    let why_locked = |cx: &mut VisualTestContext| hint(cx, "runtime-switcher", "switcher-hint");
    assert_eq!(why_locked(cx), None);
    let reasons = &REPAIR_TEXT.no_switch;
    for why in [&reasons.paused, &reasons.getting_ready] {
        fx.set_snapshot(|s| s.no_switch = Some(why.clone()));
        cx.run_until_parked();
        assert_eq!(label(cx, "runtime-switcher").as_ref(), Some(why));
        click(cx, "runtime-hermes");
        assert_eq!(fx.commands(), [], "{why}");
    }
    assert_eq!(why_locked(cx).as_ref(), Some(&reasons.getting_ready));

    fx.set_snapshot(|s| s.no_switch = None);
    have_parts(&fx, cx, vec![part(PartId::Pi, "Pi", failed("it is gone"))]);
    assert_eq!(label(cx, "runtime-switcher"), None);
    click(cx, "runtime-hermes");
    let switch = Command::SwitchRuntime(RuntimeKind::Hermes);
    assert_eq!(fx.commands(), [switch]);
}

/// Whatever holds the work back, the box takes a message and EVY gets it.
#[gpui::test]
fn i_can_send_while_evy_gets_ready(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "checking the Pi install…".into(),
    };
    let checking = part(PartId::Pi, "Pi", PartHealth::Checking);
    preparing.blocked = Some(Blocked::GettingReady {
        parts: vec![checking.clone()],
    });
    let (app, cx, mut fx) = open_app(cx, preparing);
    let to = RuntimeKind::Hermes;
    let tool = "Ollama".to_owned();
    let broken = part(PartId::Pi, "Pi", failed("it did not start"));
    for blocked in [
        Blocked::GettingReady {
            parts: vec![checking],
        },
        Blocked::Updating { tool },
        Blocked::Switching { to },
        Blocked::SwitchingBack { to },
        Blocked::Failed {
            parts: vec![broken],
        },
    ] {
        fx.set_snapshot(|s| s.blocked = Some(blocked.clone()));
        cx.run_until_parked();
        let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
        assert_eq!(reason, None, "{blocked:?}");
        click(cx, "new-chat");
        cx.simulate_input("draft");
        assert!(!disabled(cx, "send"), "{blocked:?}");
        cx.simulate_keystrokes("enter");
        assert_eq!(fx.sent_in_new_chat(), ["draft"], "{blocked:?}");
        assert_eq!(composer_text(&app, cx), "");
    }
}

#[gpui::test]
fn the_claude_model_the_agent_chats_with_is_shown(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let agents = ModelBinding {
        provider: "anthropic".into(),
        model: "claude-tested".into(),
        address: None,
        context: None,
    };
    fx.set_snapshot(|s| s.runtime.model = Some(agents));
    cx.run_until_parked();
    assert_eq!(status(&app, cx), "Ready · claude-tested");
}

#[gpui::test]
fn a_different_agent_model_is_shown(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let evys = ModelBinding {
        provider: "ollama".into(),
        model: "gemma3:4b".into(),
        address: Some("here".into()),
        context: Some(65_536),
    };
    let another = ModelBinding {
        model: "qwen3:8b".into(),
        address: Some("there".into()),
        ..evys.clone()
    };
    let shorter = ModelBinding {
        context: Some(32_768),
        ..evys.clone()
    };
    for (runtime, agents, says) in [
        (
            RuntimeKind::Hermes,
            another,
            "Hermes' profile uses qwen3:8b at there. EVY's settings say gemma3:4b at here",
        ),
        (
            RuntimeKind::Pi,
            shorter,
            "Pi's profile uses gemma3:4b at here with 32,768 tokens. \
             EVY's settings say gemma3:4b with 65,536 tokens",
        ),
    ] {
        let evys = evys.clone();
        fx.set_snapshot(|s| {
            s.runtime.kind = runtime;
            s.runtime.other_model = Some(OtherModel { agents, evys });
        });
        cx.run_until_parked();
        let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
        assert_eq!(status.as_ref(), format!("Ready · {says}"));
    }
}

fn status(app: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
        .to_string()
}

fn part(id: PartId, name: &str, health: PartHealth) -> PartStatus {
    PartStatus {
        id,
        name: name.into(),
        health,
        step: None,
        waits_for: None,
        sub_checks: Vec::new(),
        checked: None,
    }
}

fn failed(reason: &str) -> PartHealth {
    PartHealth::Failed {
        reason: reason.into(),
    }
}

/// `parts` as the engine tells of them: what holds the work back goes with them.
fn have_parts(fx: &Harness, cx: &mut VisualTestContext, parts: Vec<PartStatus>) {
    let those = |has: fn(&PartHealth) -> bool| -> Vec<PartStatus> {
        let them = parts.iter().filter(|part| has(&part.health));
        them.cloned().collect()
    };
    let broken = those(|health| matches!(health, PartHealth::Failed { .. }));
    let checking = those(|health| *health == PartHealth::Checking);
    let blocked = if !broken.is_empty() {
        Some(Blocked::Failed { parts: broken })
    } else if !checking.is_empty() {
        Some(Blocked::GettingReady { parts: checking })
    } else {
        None
    };
    fx.set_snapshot(|s| {
        s.parts = parts;
        s.blocked = blocked;
    });
    cx.run_until_parked();
}

#[gpui::test]
fn the_status_line_counts_the_checks_at_start(cx: &mut TestAppContext) {
    let mut starting = ready_snapshot();
    starting.blocked = Some(Blocked::GettingReady { parts: Vec::new() });
    let (app, cx, fx) = open_app(cx, starting);
    assert_eq!(status(&app, cx), "Getting ready…");
    let parts = |ollama: PartHealth, pi: PartHealth| {
        vec![
            part(PartId::Sync, "sync", PartHealth::Ready),
            part(PartId::Ollama, "Ollama", ollama),
            part(PartId::Pi, "Pi", pi),
        ]
    };
    let (ready, checking) = (PartHealth::Ready, PartHealth::Checking);
    have_parts(&fx, cx, parts(checking.clone(), checking.clone()));
    assert_eq!(status(&app, cx), "Getting ready · 1 of 3 checks passed");
    have_parts(&fx, cx, parts(ready.clone(), checking));
    assert_eq!(status(&app, cx), "Getting ready · 2 of 3 checks passed");
    have_parts(&fx, cx, parts(ready.clone(), ready));
    let model = ready_snapshot().model.model;
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
}

/// In the list while the parts are checked, and in the status line itself once none is, as during an
/// update.
#[gpui::test]
fn the_step_that_prepares_the_agent_is_shown(cx: &mut TestAppContext) {
    let step = "checking the Pi install…".to_owned();
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing { step: step.clone() };
    let (app, cx, fx) = open_app(cx, preparing);
    let mut pi = part(PartId::Pi, "Pi", PartHealth::Checking);
    pi.step = Some(step);
    have_parts(&fx, cx, vec![pi]);
    assert_eq!(status(&app, cx), "Getting ready · 0 of 1 checks passed");
    click(cx, "status-line");
    let line = label(cx, "part-agent.pi");
    assert_eq!(line.as_deref(), Some("Pi · Checking the Pi install…"));

    let tool = "Ollama".to_owned();
    fx.set_snapshot(|s| s.blocked = Some(Blocked::Updating { tool }));
    cx.run_until_parked();
    assert_eq!(status(&app, cx), "Preparing Pi: checking the Pi install…");
}

#[gpui::test]
fn the_status_line_lists_each_part(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    let mut ollama = part(PartId::Ollama, "Ollama", PartHealth::Checking);
    ollama.step = Some("downloading, 41%".into());
    let mut model = part(PartId::LocalModel, "the model", PartHealth::Checking);
    model.waits_for = Some(PartId::Ollama);
    let parts = vec![
        part(PartId::Sync, "sync", PartHealth::Ready),
        ollama,
        model,
        part(PartId::Pi, "Pi", PartHealth::Checking),
        part(PartId::Classifier, "the step checker", failed("no library")),
    ];
    have_parts(&fx, cx, parts);
    assert!(!has(cx, "parts"));
    click(cx, "status-line");
    for (id, line) in [
        (PartId::Sync, "Sync · Ready"),
        (PartId::Ollama, "Ollama · Downloading, 41%"),
        (PartId::LocalModel, "The model · Waiting for Ollama"),
        (PartId::Pi, "Pi · Checking"),
        (
            PartId::Classifier,
            "The step checker · Not working: no library",
        ),
    ] {
        assert_eq!(
            label(cx, &format!("part-{}", id.as_str())).as_deref(),
            Some(line)
        );
    }
    click(cx, "status-line");
    assert!(!has(cx, "parts"));
}

#[gpui::test]
fn a_failed_part_is_named_with_its_reason(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let pi = part(PartId::Pi, "Pi", failed("it did not answer in time"));
    have_parts(&fx, cx, vec![pi.clone()]);
    let pis = "Pi is not working: it did not answer in time";
    assert_eq!(status(&app, cx), pis);
    let hint = label(cx, "composer-hint").unwrap();
    assert!(hint.starts_with("Pi stopped working. Restart it"), "{hint}");

    let model = |health| part(PartId::LocalModel, "the model", health);
    have_parts(&fx, cx, vec![model(failed("it is gone")), pi]);
    let models = "The model is not working: it is gone";
    assert_eq!(status(&app, cx), format!("{models}. {pis}"));
    let why = label(cx, "composer-hint").unwrap();
    assert!(
        why.starts_with(&format!("{models}. Have it checked again")),
        "{why}"
    );

    have_parts(&fx, cx, vec![model(PartHealth::Checking)]);
    let hint = label(cx, "composer-hint").unwrap();
    assert!(hint.starts_with("Enter to send"), "{hint}");
}

/// The message of a paused task says what does not work, so the box of its chat says it no more.
#[gpui::test]
fn the_box_of_a_paused_task_says_only_what_i_can_do(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    open_ferry_plans(&fx, cx);
    fx.start_user_turn("c1", "t2", "book it", RuntimeKind::Pi);
    fx.set_snapshot(busy_in("c1"));
    let model = part(PartId::LocalModel, "the model", failed("it is gone"));
    have_parts(&fx, cx, vec![model]);
    let whole = label(cx, "composer-hint").unwrap();
    let to_do = "Have it checked again from the debug panel";
    assert!(
        whole.starts_with(&format!("The model is not working: it is gone. {to_do}")),
        "{whole}"
    );

    fx.set_snapshot(|s| s.active_turn.as_mut().unwrap().stage = TurnStage::Paused);
    cx.run_until_parked();
    let short = label(cx, "composer-hint").unwrap();
    assert!(short.starts_with(to_do), "{short}");
    assert!(whole.ends_with(&short), "{whole} / {short}");

    // Another chat has no such message.
    click(cx, "new-chat");
    assert_eq!(label(cx, "composer-hint"), Some(whole));
}

#[gpui::test]
fn the_debug_panel_tells_of_each_part_and_has_it_checked_again(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    let mut model = part(PartId::LocalModel, "the model", PartHealth::Checking);
    model.waits_for = Some(PartId::Ollama);
    let parts = vec![
        part(PartId::Ollama, "Ollama", failed("nothing answers")),
        model,
        part(PartId::Pi, "Pi", PartHealth::Ready),
    ];
    have_parts(&fx, cx, parts);
    click(cx, "toggle-debug");
    for (id, says) in [
        ("ollama", "ollama failed: nothing answers"),
        ("local_model", "local_model checking: waits for ollama"),
        ("agent.pi", "agent.pi ready"),
    ] {
        let id = format!("debug-part-{id}");
        assert_eq!(label(cx, &id).as_deref(), Some(says));
    }
    let to_end = gpui::ScrollDelta::Pixels(gpui::point(
        gpui::px(FX.debug_scroll.x),
        gpui::px(FX.debug_scroll.y),
    ));
    cx.update(|window, cx| window.scroll("debug-sections", to_end, cx));
    click(cx, "check-ollama");
    assert_eq!(fx.commands(), vec![Command::CheckPart(PartId::Ollama)]);
}

#[gpui::test]
fn the_status_line_says_what_an_ollama_install_does(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let mut ollama = part(PartId::Ollama, "Ollama", PartHealth::Checking);
    ollama.step = Some("installing".into());
    have_parts(&fx, cx, vec![ollama]);
    assert_eq!(status(&app, cx), "Getting ready · 0 of 1 checks passed");
    click(cx, "status-line");
    let line = label(cx, "part-ollama");
    assert_eq!(line.as_deref(), Some("Ollama · Installing"));

    have_parts(&fx, cx, Vec::new());
    fx.set_snapshot(|s| {
        s.model.state = ModelState::Updating {
            step: "downloading".into(),
        };
        s.blocked = Some(Blocked::Updating {
            tool: "Ollama".into(),
        });
    });
    cx.run_until_parked();
    assert_eq!(status(&app, cx), "Updating Ollama · downloading");
}

#[gpui::test]
fn the_status_line_says_when_no_step_can_be_checked(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let name = "the part that checks each step";
    let checker = |health| vec![part(PartId::Classifier, name, health)];
    let model = ready_snapshot().model.model;
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
    let why = "its library is missing";
    have_parts(&fx, cx, checker(failed(why)));
    let trouble = format!("The part that checks each step is not working: {why}");
    assert_eq!(status(&app, cx), trouble);
    assert_eq!(label(cx, "composer-hint"), Some(format!("{trouble}.")));
    have_parts(&fx, cx, checker(PartHealth::Ready));
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
}

fn highlighted(cx: &mut VisualTestContext, id: &str) -> Option<bool> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, _| window.find(id).selected())
}

/// The switcher keeps my choice while EVY goes to the other agent, runs on it and returns.
#[gpui::test]
fn the_switcher_keeps_my_choice_while_another_agent_stands_in(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    assert!(!has(cx, "standing-in"));
    let (mine, other) = (RuntimeKind::Pi, RuntimeKind::Hermes);
    let switching = |from, to| SwitchStatus {
        from,
        to,
        keeps_choice: true,
        step: SwitchStep::Start,
        started_at_ms: 0,
        error: None,
    };
    let steps = [
        (Some(switching(mine, other)), false),
        (None, true),
        (Some(switching(other, mine)), true),
    ];
    for (switch, stands_in) in steps {
        let standing_in = stands_in.then(|| StandIn {
            agent: other,
            reason: "its hook did not attach".into(),
        });
        fx.set_snapshot(|s| {
            s.switch = switch;
            s.standing_in = standing_in;
        });
        cx.run_until_parked();
        assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
        assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));
        assert_eq!(has(cx, "standing-in"), stands_in);
    }
    let says = "EVY is running on Hermes until Pi works again.";
    assert_eq!(label(cx, "standing-in").as_deref(), Some(says));

    // Mine is tried again, and the other one becomes my choice.
    for (button, kind) in [("runtime-pi", mine), ("runtime-hermes", other)] {
        click(cx, button);
        assert_eq!(fx.commands(), [Command::SwitchRuntime(kind)]);
    }
}

#[gpui::test]
fn a_rollback_highlights_the_runtime_evy_is_going_back_to(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let status = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
    };

    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Starting;
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            keeps_choice: false,
            step: SwitchStep::Start,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert_eq!(status(&app, cx).as_ref(), "Switching to Hermes…");
    assert_eq!(highlighted(cx, "runtime-pi"), Some(false));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(true));

    fx.set_snapshot(|s| {
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            keeps_choice: false,
            step: SwitchStep::RollBack,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert_eq!(
        status(&app, cx).as_ref(),
        "Couldn't switch to Hermes. Going back to Pi…"
    );
    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));
}

/// The header has one line for it, and the end of the error is what tells me what to do.
#[gpui::test]
fn i_can_read_all_of_why_a_switch_failed(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    let fail = |cx: &mut VisualTestContext, then: &str| {
        let error = "it needs Git, which does not run on this computer. ".repeat(4) + then;
        let all = format!("Couldn't switch to Hermes: {error}. Still on Pi");
        fx.set_snapshot(|s| {
            s.switch = Some(SwitchStatus {
                from: RuntimeKind::Pi,
                to: RuntimeKind::Hermes,
                keeps_choice: false,
                step: SwitchStep::Prepare,
                started_at_ms: 0,
                error: Some(error),
            });
        });
        cx.run_until_parked();
        all
    };
    let all = fail(cx, "Install it");
    assert_eq!(hint(cx, "status-line", "status-hint"), Some(all));
    // It follows the line while the pointer rests there.
    let all = fail(cx, "Update it");
    assert_eq!(label(cx, "status-hint"), Some(all));
}
