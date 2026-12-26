//! The model in the Tools panel: what it says of the agents' model, and what its button sends.

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_desktop::settings::{AppAction, desktop};
use evy_host::api::{Command, HostSnapshot};
use gpui::{TestAppContext, VisualTestContext};

use crate::harness::{binding, click, disabled, has, label, open_app, ready_snapshot};

const BUTTON: &str = "use-evys-model";

fn toggle(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleToolsPanel));
}

fn naming(model: &str) -> ModelBinding {
    ModelBinding {
        provider: "ollama".into(),
        model: model.into(),
        address: None,
        context: None,
    }
}

/// EVY calls its copy, and each of `agents` names a model of its own.
fn with(agents: &[(RuntimeKind, &str)]) -> HostSnapshot {
    let mut snapshot = ready_snapshot();
    snapshot.model.model = "evy-base".into();
    snapshot.model.endpoint = "here".into();
    let named = agents.iter().map(|(kind, model)| (*kind, naming(model)));
    snapshot.model_use.others = named.collect();
    snapshot
}

#[gpui::test]
fn agents_that_name_evys_model_are_not_spoken_of(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, with(&[]));
    toggle(cx);
    let evys = label(cx, "model-evys");
    assert_eq!(evys.as_deref(), Some("evy-base at here"));
    assert!(!has(cx, "model-agents") && !has(cx, BUTTON));
}

#[gpui::test]
fn the_button_gives_both_agents_evys_model(cx: &mut TestAppContext) {
    let both = [(RuntimeKind::Pi, "base"), (RuntimeKind::Hermes, "base")];
    let (_app, cx, mut fx) = open_app(cx, with(&both));
    toggle(cx);
    assert_eq!(
        label(cx, "model-agents").as_deref(),
        Some(
            "Pi and Hermes use base. EVY uses its own copy, evy-base, which always has the room \
             EVY needs."
        )
    );
    click(cx, BUTTON);
    assert_eq!(fx.commands(), vec![Command::UseEvysModel]);

    fx.set_snapshot(|s| s.model_use.no_change = Some("A task is running.".into()));
    cx.run_until_parked();
    assert!(disabled(cx, BUTTON));
    let why = label(cx, "model-no-change");
    assert_eq!(why.as_deref(), Some("A task is running."));

    fx.set_snapshot(|s| {
        s.model_use.no_change = None;
        s.model_use.failed = Some("It is read-only.".into());
    });
    cx.run_until_parked();
    assert!(!disabled(cx, BUTTON));
    let failed = label(cx, "model-failed");
    assert_eq!(failed.as_deref(), Some("It is read-only."));
}

#[gpui::test]
fn agents_with_different_models_are_named_one_by_one(cx: &mut TestAppContext) {
    let each = [(RuntimeKind::Pi, "mine"), (RuntimeKind::Hermes, "base")];
    let mut snapshot = with(&each);
    snapshot.model.local = false;
    let (_app, cx, _fx) = open_app(cx, snapshot);
    toggle(cx);
    assert_eq!(
        label(cx, "model-agents").as_deref(),
        Some("Pi uses mine. Hermes uses base. EVY uses evy-base.")
    );
}
