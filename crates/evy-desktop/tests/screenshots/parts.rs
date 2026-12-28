//! The scenes of EVY checking its parts, and of a task that waits for one.

use anyhow::Result;
use evy_contracts::accounts::{GoogleAccount, GoogleAccounts};
use evy_contracts::answers::{Choice, Layer, Source};
use evy_contracts::fill;
use evy_contracts::messages::{EvyMessage, FIRST_START, MessageButton, MessageKind, STOP_FIX};
use evy_contracts::parts::{
    Blocked, FixKind, PartHealth, PartId, PartStatus, REPAIR_TEXT, troubles,
};
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::settings::desktop;
use evy_host::api::model::{Found, ListedModels, SourceChange};
use evy_host::api::{Event, RuntimeState, TurnStage};
use evy_host::config::Settings;
use evy_host::fresh::now_ms;
use evy_host::runtime::profiles;
use gpui_kit::test::TestWindowExt as _;

use crate::replies::replying;
use crate::{FX, Scene, ferry};

/// The parts of a first start, two of them not ready.
fn parts_getting_ready() -> Vec<PartStatus> {
    let (ready, checking) = (PartHealth::Ready, PartHealth::Checking);
    let folder = "the folder EVY keeps its data in";
    [
        (PartId::DataFolder, folder, &ready, None),
        (PartId::ChatStore, "my saved chats", &ready, None),
        (PartId::Ollama, "Ollama", &ready, None),
        (
            PartId::LocalModel,
            "the model EVY thinks with",
            &checking,
            Some("downloading, 41%"),
        ),
        (
            PartId::Classifier,
            "the part that checks each step",
            &ready,
            None,
        ),
        (PartId::Pi, "Pi", &checking, None),
    ]
    .map(|(id, name, health, step)| PartStatus {
        id,
        name: name.into(),
        health: health.clone(),
        step: step.map(Into::into),
        waits_for: None,
        sub_checks: Vec::new(),
        checked: None,
    })
    .into()
}

/// EVY checks its parts at start, and I opened the list of them.
pub(super) fn scene_getting_ready(scene: &mut Scene) -> Result<()> {
    let parts = parts_getting_ready();
    let checking = |part: &&PartStatus| part.health == PartHealth::Checking;
    let held: Vec<PartStatus> = parts.iter().filter(checking).cloned().collect();
    scene.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Starting;
        s.blocked = Some(Blocked::GettingReady { parts: held });
        s.no_switch = Some(REPAIR_TEXT.no_switch.getting_ready.clone());
        s.parts = parts;
    });
    scene.cx.run_until_parked();
    scene.click("status-line")
}

/// What EVY says in the ferry chat, `id` in the order it came.
fn said(id: &str, text: String, buttons: Vec<MessageButton>) -> EvyMessage {
    let open = !buttons.is_empty();
    EvyMessage {
        id: id.into(),
        revision: 1,
        conversation_id: ferry().into(),
        created_at_ms: now_ms() + 1,
        kind: if open {
            MessageKind::UnsureAction
        } else {
            MessageKind::Notice
        },
        subject: id.into(),
        text,
        progress: None,
        buttons,
        details: None,
        open,
    }
}

/// The task waits, and the pointer rests on the switcher, which says why it is locked.
pub(super) fn scene_paused(scene: &mut Scene) -> Result<()> {
    paused(scene)?;
    scene.cx.update_window(scene.window, |_, window, cx| {
        window.render_frame(cx);
        window.hover("runtime-switcher", cx);
    })?;
    scene.cx.advance_clock(desktop().chat.hint_delay);
    scene.cx.run_until_parked();
    Ok(())
}

/// The model stopped working part way through a reply: the task waits, and EVY says why.
fn paused(scene: &mut Scene) -> Result<()> {
    let failed = broken(3, "it did not answer in time");
    let why = troubles(std::slice::from_ref(&failed));
    let text = fill(&REPAIR_TEXT.paused.paused, &[("why", &why)]);
    paused_for(scene, failed, text)
}

/// The part at `at` of [`parts_getting_ready`], failed for `reason`.
fn broken(at: usize, reason: &str) -> PartStatus {
    PartStatus {
        health: PartHealth::Failed {
            reason: reason.into(),
        },
        step: None,
        ..parts_getting_ready().swap_remove(at)
    }
}

/// A task that waits for `failed` part way through its reply, and what EVY says of it.
fn paused_for(scene: &mut Scene, failed: PartStatus, text: String) -> Result<()> {
    let chunks = ["I found two ferries on Saturday. Now I look at"];
    let prompt = "Book the earlier ferry for two";
    replying(scene, RuntimeKind::Pi, prompt, &chunks)?;
    scene.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Ready;
        s.blocked = Some(Blocked::Failed {
            parts: vec![failed],
        });
        s.no_switch = Some(REPAIR_TEXT.no_switch.paused.clone());
        s.active_turn.as_mut().unwrap().stage = TurnStage::Paused;
    });
    say(scene, said("paused", text, Vec::new()))
}

/// The part works again, but a step may or may not have happened: EVY asks before the task goes on.
pub(super) fn scene_repeat_or_skip(scene: &mut Scene) -> Result<()> {
    paused(scene)?;
    scene.set_snapshot(|s| s.blocked = None);
    let texts = &REPAIR_TEXT.paused;
    let step = "git push origin main";
    let buttons = vec![
        MessageButton::answer("repeat", &texts.repeat),
        MessageButton::answer("skip", &texts.skip),
    ];
    let text = fill(&texts.unsure, &[("step", step)]);
    say(scene, said("unsure", text, buttons))
}

/// EVY installs Pi again under a paused task, and I can stop it from the message and the header.
pub(super) fn scene_fixing(scene: &mut Scene) -> Result<()> {
    let texts = &REPAIR_TEXT.fix;
    let failed = broken(5, "it started and then stopped");
    let trouble = troubles(std::slice::from_ref(&failed));
    let paused = fill(&REPAIR_TEXT.paused.paused, &[("why", &trouble)]);
    let doing = fill(
        &texts.of(FixKind::Reinstall).doing,
        &[("name", &failed.name)],
    );
    paused_for(scene, failed, paused)?;
    let text = fill(&texts.working, &[("trouble", &trouble)]);
    let stop = MessageButton::answer(STOP_FIX, &texts.stop);
    let fix = EvyMessage {
        kind: MessageKind::Fix,
        progress: Some(fill(&texts.going_on, &[("doing", &doing)])),
        details: Some(trouble),
        ..said("reinstall", text, vec![stop])
    };
    scene.set_snapshot(|s| s.messages = vec![fix.clone()]);
    say(scene, fix)
}

/// A computer that EVY is new to: the chat of its first message opened by itself.
pub(super) fn scene_first_start(scene: &mut Scene) -> Result<()> {
    let texts = &REPAIR_TEXT.first_start;
    let names =
        |names: &[&str]| -> Vec<String> { names.iter().copied().map(str::to_owned).collect() };
    let what = [
        (PartId::Ollama, names(&["Ollama"])),
        (PartId::LocalModel, names(&[&texts.model])),
        (PartId::Classifier, names(&["the step checker’s library"])),
        (
            PartId::Pi,
            names(&["Node.js", "browser support", "Pi", "Pi's ACP adapter"]),
        ),
    ]
    .map(|(part, names)| texts.purpose(part, &names));
    let step = |part: PartId, name: &str, step: &str| {
        let doing = &REPAIR_TEXT.fix.of_part(part, FixKind::Install).doing;
        let doing = fill(doing, &[("name", name)]);
        fill(&REPAIR_TEXT.fix.step, &[("doing", &doing), ("step", step)])
    };
    let steps = REPAIR_TEXT
        .steps
        .download(Some(3_700_000_000), Some(8_900_000_000));
    let progress = [
        step(PartId::LocalModel, "the model EVY thinks with", &steps),
        step(PartId::Pi, "Pi", "preparing Pi…"),
    ];
    let stop = MessageButton::answer(STOP_FIX, &REPAIR_TEXT.fix.stop);
    let text = fill(&texts.installing, &[("what", &texts.what.of(&what))]);
    let message = EvyMessage {
        conversation_id: "first-start".into(),
        kind: MessageKind::Fix,
        progress: Some(progress.join("\n")),
        ..said(FIRST_START, text, vec![stop])
    };
    scene.set_snapshot(|s| {
        s.runtime.state = RuntimeState::Starting;
        s.blocked = Some(Blocked::GettingReady {
            parts: parts_getting_ready(),
        });
        s.parts = parts_getting_ready();
        s.messages = vec![message.clone()];
    });
    say(scene, message)
}

fn say(scene: &mut Scene, message: EvyMessage) -> Result<()> {
    scene.store.save_message(&message)?;
    scene.send(Event::MessageChanged(message));
    scene.cx.run_until_parked();
    Ok(())
}

/// My profiles still name the model of an EVY from before it had its copy.
pub(super) fn scene_model(scene: &mut Scene) -> Result<()> {
    let settings = Settings::defaults();
    let model = settings.model();
    scene.set_snapshot(|s| {
        let named = |kind| {
            let mut named = profiles::binding(kind, model);
            model.base().clone_into(&mut named.model);
            (kind, named)
        };
        s.model_use.others = RuntimeKind::ALL.map(named).into();
    });
    scene.cx.run_until_parked();
    scene.click("toggle-tools")
}

/// Claude answers the chat, was not used for the permissions, and a variable sets the steering.
pub(super) fn scene_answers(scene: &mut Scene) -> Result<()> {
    scene.set_snapshot(|s| {
        let choice = |layer| {
            let source = if layer == Layer::Chat {
                Source::Claude
            } else {
                Source::Local
            };
            let set_by = (layer == Layer::Steering).then_some("EVY_STEERING_MODEL");
            (layer, Choice { source, set_by })
        };
        s.sources.choices = Layer::ALL.map(choice).into();
        s.sources.claude_model = "claude-sonnet-5-6".into();
        s.model_use.chat = Some("claude-sonnet-5-6".into());
        s.sources.change = Some(SourceChange {
            layer: Layer::Permissions,
            source: Source::Claude,
            step: None,
            failed: Some("it did not answer in time".into()),
        });
    });
    scene.cx.run_until_parked();
    scene.click("toggle-tools")
}

/// Google ended the sign-in of my account, and connecting it again failed.
pub(super) fn scene_google_account(scene: &mut Scene) -> Result<()> {
    scene.set_snapshot(|s| {
        s.google = GoogleAccounts {
            set_up: true,
            account: Some(GoogleAccount {
                email: "alex@example.com".into(),
                signed_out: true,
            }),
            signing_in: false,
            failure: Some(
                "EVY did not connect a Google account: nobody finished the sign-in page in time."
                    .into(),
            ),
        };
    });
    scene.cx.run_until_parked();
    scene.click("toggle-tools")
}

/// A server on another computer, and what is there.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OtherModel {
    address: String,
    host: String,
    models: Vec<String>,
    default: String,
}

/// I choose a model on another computer: its server told which it has.
pub(super) fn scene_model_form(scene: &mut Scene) -> Result<()> {
    let there = &FX.other_model;
    scene_model(scene)?;
    // The address in the box is the one in use when the form opens.
    scene.set_snapshot(|s| {
        s.model_use.pair.address.clone_from(&there.address);
        s.model_use.profiles = s.model_use.others.clone();
        let named = s.model_use.profiles.values_mut();
        named.for_each(|named| named.address = Some(s.model.endpoint.clone()));
        s.model_use.listed = Some(ListedModels {
            asked: there.address.clone(),
            address: there.address.clone(),
            elsewhere: Some(there.host.clone()),
            found: Found::Models {
                models: there.models.clone(),
                defaults: vec![there.default.clone()],
                proposed: Some(there.default.clone()),
            },
        });
    });
    scene.cx.run_until_parked();
    scene.click("change-model")
}

/// What the change replaces, before I confirm it.
pub(super) fn scene_model_dialog(scene: &mut Scene) -> Result<()> {
    scene_model_form(scene)?;
    scene.click("check-model")
}
