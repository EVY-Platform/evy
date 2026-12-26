//! The scene of EVY checking its parts.

use anyhow::Result;
use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus};
use evy_host::api::{PromptRefusal, RuntimeState};

use crate::Scene;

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
        s.refuses = Some(PromptRefusal::NotReady);
        s.blocked = Some(Blocked::GettingReady { parts: held });
        s.parts = parts;
    });
    scene.cx.run_until_parked();
    scene.click("status-line")
}
