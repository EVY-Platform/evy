//! A fix that a check of a step asks for, for something that fails no part.

use evy_host::engine::{FixSeam, FixState};

use super::*;

const WHY: &str = "Chrome is not installed, and EVY installs it";

/// A host whose public pages wait for a fix, and what says how the fix is.
async fn fixing() -> (HostFixture, watch::Sender<FixState>, Host) {
    let (state, seen) = watch::channel(FixState::Wanted);
    let mut opts = Opts::default();
    opts.hooks.fix = Some(FixSeam {
        tool: call("public_page")["tool"].as_str().unwrap().to_owned(),
        why: WHY.to_owned(),
        state: seen,
    });
    let (fixture, host) = approval_host(opts).await;
    (fixture, state, host)
}

/// The task in the returned chat asked for a page, and is paused for the fix.
async fn paused_for_the_fix(host: &mut Host) -> String {
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    hook.run("read", call("workspace_read")).await;
    let reply = hook.check("page", call("public_page")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    host.paused(&chat).await;
    assert_eq!(host.said_in(&chat).await, [paused_text(WHY)]);
    chat
}

#[tokio::test]
async fn a_fix_asked_from_a_hook_check_pauses_and_the_call_did_not_start() {
    let (fixture, state, mut host) = fixing().await;
    let chat = paused_for_the_fix(&mut host).await;
    host.nothing_ran(&fixture);
    host.wait_snap("every part works", |s| {
        s.blocked.is_none() && s.runtime.agent.is_some()
    })
    .await;
    assert_eq!(stage(&host.snap(), &chat), Some(TurnStage::Paused));
    state.send(FixState::Done).unwrap();
    host.goes_on(&chat).await;
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    hook.run("page", call("public_page")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn stop_on_the_fix_ends_the_task_it_paused_and_keeps_the_line() {
    let (fixture, state, mut host) = fixing().await;
    let chat = paused_for_the_fix(&mut host).await;
    let next = message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    fixture.fakes.pi.release_turns().unwrap();
    let held = "I stopped the installation of Chrome.";
    state.send(FixState::Stopped(held.to_owned())).unwrap();
    let ended = host.finish(&chat).await;
    assert_eq!(ended.error.as_deref(), Some(held));
    host.echoes_next(&next).await;
    host.shutdown().await;
}
