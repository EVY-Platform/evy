//! The model in the Tools panel: what it says of the agents' model, and what its button sends.

use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_desktop::settings::{AppAction, desktop};
use evy_host::api::model::{Found, ListedModels, ModelPair, PairChange};
use evy_host::api::{Command, HostSnapshot, OtherModel};
use gpui::{TestAppContext, VisualTestContext};
use gpui_kit::test::TestWindowExt as _;

use crate::harness::{Harness, binding, click, disabled, has, label, open_app, ready_snapshot};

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

#[gpui::test]
fn what_i_chose_for_the_chat_is_named_in_place_of_evys_model(cx: &mut TestAppContext) {
    let mut snapshot = with(&[(RuntimeKind::Pi, "mine")]);
    snapshot.model_use.chat = Some("claude-test".into());
    let (_app, cx, fx) = open_app(cx, snapshot);
    toggle(cx);
    let agents = label(cx, "model-agents");
    let said = "Pi uses mine. I chose claude-test for the chat.";
    assert_eq!(agents.as_deref(), Some(said));
    let button = label(cx, BUTTON);
    assert_eq!(button.as_deref(), Some("Use claude-test in Pi and Hermes"));
    let replies = label(cx, "empty-replies");
    let from = "Replies come from claude-test at Anthropic.";
    assert_eq!(replies.as_deref(), Some(from));

    fx.set_snapshot(|s| {
        let (agents, evys) = (naming("mine"), naming("claude-test"));
        s.runtime.other_model = Some(OtherModel { agents, evys });
    });
    cx.run_until_parked();
    let replies = label(cx, "empty-replies");
    assert_eq!(replies.as_deref(), Some("Replies come from mine."));
}

#[gpui::test]
fn another_pair_leaves_the_chat_where_i_chose_it(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |s| {
        s.model_use.chat = Some("claude-test".into());
        s.model_use.profiles = [(RuntimeKind::Pi, naming("claude-test"))].into();
    });
    form.finds("here", two_models());
    (form.cx).update(|window, cx| window.click("check-model", cx));
    form.cx.run_until_parked();
    let keeps = "Pi and Hermes keep what they use, as I chose claude-test for the chat.";
    assert_eq!(form.label("model-replaces").as_deref(), Some(keeps));
}

/// The form is open on the address `here`, where EVY uses `mine`.
fn form_open(cx: &mut TestAppContext, set: impl FnOnce(&mut HostSnapshot)) -> Form<'_> {
    let mut snapshot = ready_snapshot();
    snapshot.model_use.pair = pair("here", "mine");
    set(&mut snapshot);
    let (_app, cx, mut fx) = open_app(cx, snapshot);
    toggle(cx);
    click(cx, "change-model");
    assert_eq!(fx.commands(), [list("here")]);
    Form { cx, fx }
}

struct Form<'a> {
    cx: &'a mut VisualTestContext,
    fx: Harness,
}

impl Form<'_> {
    fn set(&mut self, set: impl FnOnce(&mut HostSnapshot)) {
        self.fx.set_snapshot(set);
        self.cx.run_until_parked();
    }

    /// EVY's answer to the address `asked`, which is of this computer.
    fn finds(&mut self, asked: &str, found: Found) {
        self.finds_on(None, asked, found);
    }

    /// Its answer to one that is of the computer `host`.
    fn finds_on(&mut self, host: Option<&str>, asked: &str, found: Found) {
        let listed = ListedModels {
            asked: asked.into(),
            address: format!("{asked}!"),
            elsewhere: host.map(Into::into),
            found,
        };
        self.set(|s| s.model_use.listed = Some(listed));
    }

    fn label(&mut self, id: &str) -> Option<String> {
        label(self.cx, id)
    }
}

fn pair(address: &str, model: &str) -> ModelPair {
    ModelPair {
        address: address.into(),
        model: model.into(),
    }
}

fn list(address: &str) -> Command {
    Command::ListModels {
        address: address.into(),
    }
}

/// `other` and `evys`, which is EVY's default.
fn two_models() -> Found {
    Found::Models {
        models: vec!["other".into(), "evys".into()],
        defaults: vec!["evys".into()],
        proposed: Some("evys".into()),
    }
}

#[gpui::test]
fn i_confirm_what_a_change_replaces_before_it_is_made(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |s| {
        let mut named = naming("base");
        named.address = Some("there".into());
        let its_own = |kind: RuntimeKind| ModelBinding {
            provider: kind.as_str().into(),
            ..named.clone()
        };
        s.model_use.profiles = RuntimeKind::ALL.map(|kind| (kind, its_own(kind))).into();
    });
    assert!(disabled(form.cx, "check-model"), "nothing is listed");
    form.finds("here", Found::Asking);
    let asking = form.label("models-asked");
    assert_eq!(asking.as_deref(), Some("Asking here! for its models"));

    form.finds("here", two_models());
    assert!(!has(form.cx, "model-sent-there"), "it is on this computer");
    let replies = form.label("empty-replies");
    let here = "Replies come from a model running on this computer.";
    assert_eq!(replies.as_deref(), Some(here));
    let default = form.label("model-choice-evys");
    assert_eq!(default.as_deref(), Some("evys (matches EVY’s default)"));
    (form.cx).update(|window, cx| window.double_click("check-model", cx));
    form.cx.run_until_parked();
    assert_eq!(form.fx.commands(), [], "a second click confirms nothing");
    assert!(!has(form.cx, "close-model-form"), "Cancel is the way out");
    let replaces = form.label("model-replaces");
    assert_eq!(
        replaces.as_deref(),
        Some(
            "This also changes the model Pi and Hermes use. Pi currently uses base at there. \
             Hermes currently uses the same."
        )
    );
    click(form.cx, "cancel-model");
    assert!(!has(form.cx, "model-dialog"));
    assert_eq!(form.fx.commands(), []);

    for (clicked, model) in [(None, "evys"), (Some("model-choice-other"), "other")] {
        if let Some(id) = clicked {
            click(form.cx, id);
        }
        click(form.cx, "check-model");
        click(form.cx, "confirm-model");
        let change = Command::ChangeModel(pair("here!", model));
        assert_eq!(form.fx.commands(), [change]);
        assert!(!has(form.cx, "model-dialog"));
    }
}

#[gpui::test]
fn the_form_closes_once_evy_uses_what_i_chose(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |_| {});
    form.finds_on(Some("studio"), "here", two_models());
    let sent = form.label("model-sent-there").unwrap_or_default();
    assert!(sent.contains("are sent to studio."), "{sent}");
    click(form.cx, "check-model");
    click(form.cx, "confirm-model");
    let chosen = pair("here!", "evys");
    let change = |failed: Option<&str>| PairChange {
        pair: chosen.clone(),
        failed: failed.map(Into::into),
    };
    form.set(|s| {
        s.model_use.change = Some(change(None));
        s.model_use.no_pair_change = Some("EVY is checking.".into());
    });
    let checking = form.label("model-checking");
    assert_eq!(checking.as_deref(), Some("Checking evys at here!"));
    assert!(disabled(form.cx, "check-model"));
    assert!(!has(form.cx, "model-no-pair-change"), "it says so already");

    form.set(|s| {
        s.model_use.change = Some(change(Some("it is too slow")));
        s.model_use.no_pair_change = None;
    });
    let failed = form.label("model-not-used");
    let why = "EVY does not use evys at here!: it is too slow";
    assert_eq!(failed.as_deref(), Some(why));
    assert!(!disabled(form.cx, "check-model"), "I can try again");

    form.set(|s| {
        s.model_use.change = None;
        s.model_use.pair = chosen.clone();
        (s.model.local, s.model.endpoint) = (false, chosen.address.clone());
    });
    let replies = form.label("empty-replies");
    let there = "Replies come from the model at here!.";
    assert_eq!(replies.as_deref(), Some(there));
    assert!(!has(form.cx, "model-form") && !has(form.cx, "model-not-used"));
    assert!(has(form.cx, "change-model"));
}

/// What was listed belongs to the address it was asked for.
#[gpui::test]
fn another_address_is_asked_for_its_own_models(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |_| {});
    form.finds("here", two_models());
    click(form.cx, "check-model");
    click(form.cx, "model-address");
    form.cx.simulate_keystrokes("end");
    form.cx.simulate_input("2");
    assert!(!has(form.cx, "model-dialog") && !has(form.cx, "model-choice-evys"));
    assert!(disabled(form.cx, "check-model"));
    form.cx.simulate_keystrokes("enter");
    assert_eq!(form.fx.commands(), [list("here2")]);
    assert!(!has(form.cx, "model-choice-evys"), "those are of `here`");

    form.finds("here2", Found::Failed("It must be https".into()));
    let failed = form.label("models-failed");
    assert_eq!(failed.as_deref(), Some("It must be https"));
    let none = Found::Models {
        models: Vec::new(),
        defaults: Vec::new(),
        proposed: None,
    };
    form.finds("here2", none);
    let none = form.label("models-none");
    assert_eq!(none.as_deref(), Some("There is no model at here2!"));
    assert!(disabled(form.cx, "check-model"));
    click(form.cx, "list-models");
    assert_eq!(form.fx.commands(), [list("here2")]);
}

#[gpui::test]
fn a_field_a_variable_sets_is_fixed(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |s| {
        s.model_use.set_by.address = Some("ITS_ADDRESS");
    });
    let address = form.label("model-address-set");
    let fixed = "Address here · set by ITS_ADDRESS, change it there";
    assert_eq!(address.as_deref(), Some(fixed));
    assert!(!has(form.cx, "model-address") && !has(form.cx, "list-models"));
    form.finds("here", two_models());
    assert!(has(form.cx, "model-choice-evys"));

    form.set(|s| {
        s.model_use.set_by.address = None;
        s.model_use.set_by.model = Some("ITS_MODEL");
    });
    let model = form.label("model-name-set");
    let fixed = "Model mine · set by ITS_MODEL, change it there";
    assert_eq!(model.as_deref(), Some(fixed));
    assert!(has(form.cx, "model-address") && !has(form.cx, "model-choice-evys"));
    click(form.cx, "check-model");
    click(form.cx, "confirm-model");
    let change = Command::ChangeModel(pair("here!", "mine"));
    assert_eq!(form.fx.commands(), [change]);
}

#[gpui::test]
fn a_change_that_is_refused_says_why(cx: &mut TestAppContext) {
    let mut form = form_open(cx, |_| {});
    form.finds("here", two_models());
    click(form.cx, "check-model");
    form.set(|s| s.model_use.no_pair_change = Some("A task is running.".into()));
    let why = form.label("model-no-pair-change");
    assert_eq!(why.as_deref(), Some("A task is running."));
    assert!(!has(form.cx, "model-dialog") && disabled(form.cx, "check-model"));
    click(form.cx, "close-model-form");
    assert!(!has(form.cx, "model-form"));
}
