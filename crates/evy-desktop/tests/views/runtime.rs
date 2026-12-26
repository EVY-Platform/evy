//! What the window says and offers for the engine's state: runtime switches, readiness, the
//! classifier and missed runs.

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::schedule::Occurrence;
use evy_desktop::app_view::AppView;
use evy_host::api::{
    ClassifierStatus, Command, MissedSchedule, ModelState, OtherModel, PromptRefusal, RuntimeState,
    SwitchStatus, SwitchStep,
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt as _;

use crate::harness::{click, composer_text, has, label, open_app, ready_snapshot};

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

#[gpui::test]
fn the_status_line_says_what_an_ollama_install_does(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(|s| {
        s.model.state = ModelState::Installing {
            step: "downloading".into(),
        };
    });
    cx.run_until_parked();
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert!(
        status.starts_with("Installing Ollama · downloading"),
        "{status}"
    );
}

#[gpui::test]
fn the_status_line_says_when_no_step_can_be_checked(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    let status = |app: &Entity<AppView>, cx: &mut VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat().read(cx).status_line())
            .to_string()
    };
    let model = ready_snapshot().model.model;
    assert_eq!(status(&app, cx), format!("Ready · {model}"));
    let why = "the step checker’s library is missing. Run `fetch` and start EVY again.";
    fx.set_snapshot(|s| s.classifier = ClassifierStatus::Failed(why.into()));
    cx.run_until_parked();
    assert_eq!(
        status(&app, cx),
        format!("EVY can’t check steps, so no task can use a tool: {why}")
    );
    fx.set_snapshot(|s| s.classifier = ClassifierStatus::Ready);
    cx.run_until_parked();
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
