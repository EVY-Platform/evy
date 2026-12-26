//! What the window says and offers for the engine's state: runtime switches, readiness, the
//! classifier and missed runs.

use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::schedule::Occurrence;
use evy_desktop::app_view::AppView;
use evy_host::api::{
    Command, MissedSchedule, ModelState, OtherModel, PromptRefusal, RuntimeState, SwitchStatus,
    SwitchStep,
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt as _;

use crate::fixture::FX;
use crate::harness::{Harness, click, composer_text, has, label, open_app, ready_snapshot};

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

#[gpui::test]
fn the_composer_is_disabled_with_a_reason_unless_the_runtime_is_ready(cx: &mut TestAppContext) {
    let mut preparing = ready_snapshot();
    preparing.runtime.state = RuntimeState::Preparing {
        step: "checking the Pi install…".into(),
    };
    preparing.refuses = Some(PromptRefusal::NotReady);
    let (app, cx, mut fx) = open_app(cx, preparing);
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };
    let r = reason(&app, cx).expect("disabled while preparing");
    assert!(r.contains("getting Pi ready"), "{r}");
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Preparing Pi: checking the Pi install…");

    cx.simulate_input("draft");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert_eq!(composer_text(&app, cx), "draft");

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Draining;
        s.refuses = Some(PromptRefusal::Switching {
            to: RuntimeKind::Hermes,
        });
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Drain,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    let r = reason(&app, cx).expect("disabled while switching");
    assert!(r.contains("Hermes"), "{r}");

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Failed {
            error: "Pi did not start".into(),
        };
        s.refuses = Some(PromptRefusal::RuntimeFailed);
        s.switch = None;
    });
    cx.run_until_parked();
    assert!(reason(&app, cx).is_some());

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.refuses = None;
    });
    cx.run_until_parked();
    assert_eq!(reason(&app, cx), None);
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    let model = ready_snapshot().model.model;
    assert_eq!(status.as_ref(), format!("Ready · {model}"));
    cx.simulate_keystrokes("enter");
    assert_eq!(fx.sent_in_new_chat(), ["draft"]);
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
    let (blocked, refuses) = if !broken.is_empty() {
        let blocked = Blocked::Failed { parts: broken };
        (Some(blocked), Some(PromptRefusal::RuntimeFailed))
    } else if !checking.is_empty() {
        let blocked = Blocked::GettingReady { parts: checking };
        (Some(blocked), Some(PromptRefusal::NotReady))
    } else {
        (None, None)
    };
    fx.set_snapshot(|s| {
        s.parts = parts;
        s.blocked = blocked;
        s.refuses = refuses;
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
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
            .expect("a message is refused")
    };
    let pi = part(PartId::Pi, "Pi", failed("it did not answer in time"));
    have_parts(&fx, cx, vec![pi.clone()]);
    let pis = "Pi is not working: it did not answer in time";
    assert_eq!(status(&app, cx), pis);
    assert!(reason(&app, cx).starts_with("Pi stopped working. Restart it"));

    let model = |health| part(PartId::LocalModel, "the model", health);
    have_parts(&fx, cx, vec![model(failed("it is gone")), pi]);
    let models = "The model is not working: it is gone";
    assert_eq!(status(&app, cx), format!("{models}. {pis}"));
    let why = reason(&app, cx);
    assert!(
        why.starts_with(&format!("{models}. Have it checked again")),
        "{why}"
    );

    have_parts(&fx, cx, vec![model(PartHealth::Checking)]);
    let why = reason(&app, cx);
    assert!(why.contains("getting the model ready"), "{why}");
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
    // The step checker gives its reason as whole sentences.
    let why = "its library is missing. Run `fetch`. Start EVY again";
    have_parts(&fx, cx, checker(failed(&format!("{why}."))));
    let trouble = format!("The part that checks each step is not working: {why}");
    assert_eq!(status(&app, cx), trouble);
    let refused = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    let refused = refused.expect("a message is refused");
    // Its reason ends with what to do: a check from the debug panel does not bring it back.
    assert_eq!(refused, format!("{trouble}."));
    have_parts(&fx, cx, checker(PartHealth::Ready));
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
}

#[gpui::test]
fn the_missed_run_card_sends_the_owners_choice_and_goes_with_its_schedule(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    assert!(!has(cx, "missed-run") && !has(cx, "missed-skip"));
    let missed = |runs: i64| MissedSchedule {
        conversation_id: "quiz".into(),
        prompt: "Ask me a geography question".into(),
        version: format!("missed-{runs}"),
        occurrences: (0..runs)
            .map(|run| Occurrence::due("geography-quiz", run))
            .collect(),
        capped: false,
    };
    for (runs, run_label, skip_label) in [(1, "Run", "Skip"), (3, "Run once", "Skip all")] {
        fx.set_snapshot(|s| s.missed_schedules = vec![missed(runs)]);
        cx.run_until_parked();
        assert_eq!(label(cx, "missed-run").as_deref(), Some(run_label));
        assert_eq!(label(cx, "missed-skip").as_deref(), Some(skip_label));
        for (button, run) in [("missed-run", true), ("missed-skip", false)] {
            click(cx, button);
            let version = missed(runs).version;
            assert_eq!(fx.commands(), vec![Command::ResolveMissed { version, run }]);
        }
    }
    fx.set_snapshot(|s| s.missed_schedules.clear());
    cx.run_until_parked();
    assert!(!has(cx, "missed-run") && !has(cx, "missed-skip"));
}

fn highlighted(cx: &mut VisualTestContext, id: &str) -> Option<bool> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, _| window.find(id).selected())
}

#[gpui::test]
fn a_rollback_highlights_the_runtime_evy_is_going_back_to(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let status = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
    };
    let reason = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason())
    };

    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));

    fx.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Starting;
        s.refuses = Some(PromptRefusal::Switching {
            to: RuntimeKind::Hermes,
        });
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
            step: SwitchStep::Start,
            started_at_ms: 0,
            error: None,
        });
    });
    cx.run_until_parked();
    assert_eq!(status(&app, cx).as_ref(), "Switching to Hermes…");
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is switching to Hermes. You can send once it's done.")
    );
    assert_eq!(highlighted(cx, "runtime-pi"), Some(false));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(true));

    fx.set_snapshot(|s| {
        s.refuses = Some(PromptRefusal::SwitchingBack {
            to: RuntimeKind::Pi,
        });
        s.switch = Some(SwitchStatus {
            from: RuntimeKind::Pi,
            to: RuntimeKind::Hermes,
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
    assert_eq!(
        reason(&app, cx).as_deref(),
        Some("EVY is going back to Pi. You can send once it's done.")
    );
    assert_eq!(highlighted(cx, "runtime-pi"), Some(true));
    assert_eq!(highlighted(cx, "runtime-hermes"), Some(false));
}
