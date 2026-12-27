//! What answers each use of a model, in the Tools panel: what it shows, and what a click sends.

use evy_contracts::answers::{Choice, Layer, Source};
use evy_desktop::settings::{AppAction, desktop};
use evy_host::api::model::SourceChange;
use evy_host::api::{Command, HostSnapshot};
use gpui::{TestAppContext, VisualTestContext};

use crate::harness::{binding, click, has, label, open_app, ready_snapshot};

fn toggle(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleToolsPanel));
}

/// Everything is local, and `EVY_STEERING_MODEL` says so for the steering.
fn local() -> HostSnapshot {
    let mut snapshot = ready_snapshot();
    let choice = |layer| {
        let variable = "EVY_STEERING_MODEL";
        let set_by = (layer == Layer::Steering).then_some(variable);
        let source = Source::Local;
        (layer, Choice { source, set_by })
    };
    snapshot.sources.choices = Layer::ALL.map(choice).into();
    snapshot.sources.claude_model = "claude-test".into();
    snapshot
}

#[gpui::test]
fn a_build_without_a_choice_shows_none(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    toggle(cx);
    assert!(has(cx, "model-section") && !has(cx, "answers-section"));
}

#[gpui::test]
fn each_use_is_chosen_by_itself(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, local());
    toggle(cx);
    let about = label(cx, "answers-about").unwrap();
    assert!(about.contains("claude-test"), "{about}");
    for (id, layer) in [
        ("answers-chat-claude", Layer::Chat),
        ("answers-permissions-claude", Layer::Permissions),
    ] {
        click(cx, id);
        let source = Source::Claude;
        assert_eq!(fx.commands(), vec![Command::ChooseSource { layer, source }]);
    }
    let replies = |cx: &mut VisualTestContext| label(cx, "empty-replies").unwrap();
    let here = "Replies come from a model running on this computer.";
    assert_eq!(replies(cx), here);
    fx.set_snapshot(|s| {
        s.sources.choices.get_mut(&Layer::Chat).unwrap().source = Source::Claude;
    });
    cx.run_until_parked();
    assert_eq!(replies(cx), "Replies come from claude-test at Anthropic.");
    let set_by = label(cx, "answers-steering-set-by").unwrap();
    assert!(set_by.contains("EVY_STEERING_MODEL"), "{set_by}");
    click(cx, "answers-steering-claude");
    assert_eq!(fx.commands(), vec![], "the variable sets it");
}

#[gpui::test]
fn a_change_is_followed_until_it_is_made_or_not(cx: &mut TestAppContext) {
    let mut snapshot = local();
    let mut change = SourceChange {
        layer: Layer::Permissions,
        source: Source::Claude,
        failed: None,
    };
    snapshot.sources.change = Some(change.clone());
    snapshot.sources.no_change = Some("busy".into());
    let (_app, cx, mut fx) = open_app(cx, snapshot);
    toggle(cx);
    assert!(has(cx, "answers-checking") && !has(cx, "answers-no-change"));
    click(cx, "answers-chat-claude");
    assert_eq!(fx.commands(), vec![]);

    change.failed = Some("nobody is signed in".into());
    fx.set_snapshot(|s| s.sources.change = Some(change));
    cx.run_until_parked();
    let failed = label(cx, "answers-failed").unwrap();
    assert!(failed.contains("nobody is signed in"), "{failed}");
    assert_eq!(label(cx, "answers-no-change").as_deref(), Some("busy"));
}
