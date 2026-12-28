//! The scenes in which a reply is in progress.

use anyhow::Result;
use evy_contracts::record::SteeringMessage;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{ActiveTurn, ChunkKind, Event, RuntimeState};
use evy_host::fresh::now_ms;

use crate::prompts::waiting;
use crate::{Scene, ferry, rich_snapshot, seed};

pub(super) fn scene_streaming(scene: &mut Scene) -> Result<()> {
    let chunks = [
        "Your booking code is ",
        "**ZX-4471**. Show it at the ",
        "gate together with",
    ];
    let prompt = "And what was my booking code again?";
    replying(scene, RuntimeKind::Pi, prompt, &chunks)
}

/// `runtime` is part way through its reply to `prompt` in the open chat.
pub(super) fn replying(
    scene: &mut Scene,
    runtime: RuntimeKind,
    prompt: &str,
    chunks: &[&str],
) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.selected_runtime = runtime;
        s.runtime.kind = runtime;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            stage: evy_host::api::TurnStage::Sent,
            conversation_id: ferry().into(),
            message_id: None,
            runtime,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 1_200,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    scene.stream(ferry(), prompt, runtime, chunks);
    Ok(())
}

/// Two messages wait under the reply in progress, and one in a new chat that only the sidebar lists.
pub(super) fn scene_queued(scene: &mut Scene) -> Result<()> {
    scene_streaming(scene)?;
    scene.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", ferry(), "Then remind me an hour before boarding"),
            waiting("m2", "new-chat", "Find a pharmacy open on Sunday"),
            waiting(
                "m3",
                ferry(),
                "And check whether the 07:30 ferry still leaves from gate E7, because last time \
                 it had moved and I nearly missed it",
            ),
        ];
    });
    Ok(())
}

/// Hermes replies and cannot take a correction: the first of the two waiting messages says so.
pub(super) fn scene_queued_no_steering(scene: &mut Scene) -> Result<()> {
    let chunks = ["Take the **08:00** ferry on Saturday and start with"];
    let prompt = "Plan a weekend on Aegina";
    replying(scene, RuntimeKind::Hermes, prompt, &chunks)?;
    scene.set_snapshot(|s| {
        s.waiting = vec![
            waiting("m1", ferry(), "Make it Hydra instead"),
            waiting("m2", ferry(), "And leave Sunday evening free"),
        ];
    });
    Ok(())
}

/// The reply in progress took one waiting message and carries on below it. The other still waits.
pub(super) fn scene_steered(scene: &mut Scene) -> Result<()> {
    scene_queued(scene)?;
    scene.cx.run_until_parked();
    scene.send(Event::PromptSteered {
        message_id: "m1".into(),
        turn_id: format!("{}-streaming", ferry()),
        message: SteeringMessage {
            text: "Then remind me an hour before boarding".into(),
            reply_bytes: "Your booking code is **ZX-4471**. Show it at the gate together with"
                .len(),
            tool_calls: 0,
        },
    });
    scene.send(Event::Chunk {
        conversation_id: ferry().into(),
        kind: ChunkKind::Message,
        text: " your ID. I'll remind you at **06:30**, an hour before".into(),
    });
    scene.set_snapshot(|s| s.waiting.retain(|prompt| prompt.message_id != "m1"));
    Ok(())
}

/// The first reply of a new chat streams while I read another chat: the composer offers "Show reply"
/// (the way back to it and its Stop button), and the sidebar lists that chat.
pub(super) fn scene_reply_elsewhere(scene: &mut Scene) -> Result<()> {
    seed(&scene.store, 2);
    let snapshot = rich_snapshot(&scene.store);
    let new_chat = "0193b6f4-1d2e-7f30-8a4b-5c6d7e8f9a0b";
    let prompt = "Suggest three day trips from Athens";
    scene.set_snapshot(|s| {
        *s = snapshot;
        s.runtime.state = RuntimeState::Busy;
        s.active_turn = Some(ActiveTurn {
            stage: evy_host::api::TurnStage::Sent,
            conversation_id: new_chat.into(),
            message_id: None,
            runtime: RuntimeKind::Pi,
            user_text: prompt.into(),
            started_at_ms: now_ms() - 2_400,
            cancelling: false,
            scheduled: false,
        });
    });
    scene.send(Event::StoreChanged);
    scene.cx.run_until_parked();
    scene.stream(
        new_chat,
        prompt,
        RuntimeKind::Pi,
        &["1. **Cape Sounion**: the temple of Poseidon at sunset"],
    );
    scene.cx.run_until_parked();
    scene.open_conversation(ferry())?;
    Ok(())
}
