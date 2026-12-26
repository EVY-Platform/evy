//! What ends a fix that would go on for ever, and what waits for one.

use evy_host::deps::fake::FakeTool;
use evy_host::deps::provider::Resolved;

use super::*;
use crate::tools::{Computer, NEW};

/// How long a fix of these tests may say nothing.
fn silent() -> Duration {
    window() / 10
}

fn impatient(bench: &Bench) -> Opts {
    let mut opts = bench.opts();
    opts.settings = Some(settings::unhurried(|o| {
        o.timing.fixes.silent_timeout = silent();
    }));
    opts
}

#[tokio::test]
async fn a_fix_that_reports_progress_is_not_ended_as_silent() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start_with(impatient(&bench));
    let run = bench.run().await;
    for step in ["one", "two", "three"] {
        host.clock.advance(silent() * 3 / 4);
        run.progress.report(step);
        let says = |m: &EvyMessage| m.progress.as_ref().is_some_and(|p| p.ends_with(step));
        host.fix(step, says).await;
    }
    assert!(!run.end.is_closed());
    bench.checks.works(OLLAMA);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_silent_fix_is_ended_at_its_limit() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install), (OLLAMA, FixKind::StartAgain)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start_with(impatient(&bench));
    let run = bench.run().await;
    host.offers(&[STOP]).await;
    host.clock.advance(silent() * 3 / 4);
    host.held_then_withdrawn().await;
    assert!(!run.end.is_closed());
    host.clock.advance(silent() / 2);
    let next = bench.run_of(OLLAMA, FixKind::StartAgain).await;
    assert!(run.end.is_closed());
    let message = host.fix("one is spent", |m| record(m).len() == 1).await;
    let minutes = (silent().as_secs() / 60).to_string();
    let silent = fill(&texts().record.silent, &[("minutes", &minutes)]);
    assert_eq!(record(&message), [line(FixKind::Install, &failed(&silent))]);
    bench.checks.works(OLLAMA);
    next.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

/// The model of `host` breaks, and EVY fixes it.
async fn break_and_fix(bench: &mut Bench, host: &mut Host) {
    bench.break_part(host, MODEL);
    let run = bench.run().await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.fixed().await;
    host.wait_ready(RuntimeKind::Pi).await;
}

fn window() -> Duration {
    Settings::defaults().engine().fixes.repeat_window
}

#[tokio::test]
async fn a_second_break_inside_the_window_goes_straight_to_tell_me() {
    let mut bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let mut host = bench.ready().await;
    break_and_fix(&mut bench, &mut host).await;
    break_and_fix(&mut bench, &mut host).await;
    host.clock.advance(window() / 2);
    bench.break_part(&host, MODEL);
    let told = host.offers(&["try_again"]).await;
    assert_eq!(record(&told), [texts().record.repeated.as_str()]);
    // I say so, and it is as if nothing had been.
    host.press(&told, "try_again");
    let run = bench.run().await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.fixed().await;
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_break_just_outside_the_window_starts_the_list() {
    let mut bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let mut host = bench.ready().await;
    break_and_fix(&mut bench, &mut host).await;
    break_and_fix(&mut bench, &mut host).await;
    host.clock.advance(window());
    break_and_fix(&mut bench, &mut host).await;
    bench.end(host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_of_evys_own_waits_for_a_pause_a_question_and_a_fix() {
    let bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let Bench {
        checks,
        mut runs,
        handlers,
        ..
    } = bench;
    let computer = Computer::new();
    let node: &FakeTool = computer.tool("node");
    node.publish(NEW);
    computer.host.fakes.pi.hold_turns().unwrap();
    let part_checks: Arc<dyn PartChecks> = checks.clone();
    let mut opts = Opts {
        checks: Some(part_checks),
        ..Opts::default()
    };
    opts.hooks.fixes = handlers;
    let mut host = computer.start_with(opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    // It is let through, and no result comes back.
    let reply = hook.check("page", call("public_page")).await;
    assert!(allowed(&reply), "{reply}");
    checks.breaks(MODEL);
    host.first_check();
    let run = timeout(TIMING.timeout(), runs.recv())
        .await
        .unwrap()
        .unwrap();
    host.paused(&chat).await;
    let latest = |s: &HostSnapshot| {
        (s.tools.iter()).any(|t| t.tool == "node" && t.latest.as_deref() == Some(NEW))
    };
    host.wait_snap("the new version is known", latest).await;
    assert_eq!(node.updates(), 0, "during a pause and a fix");
    assert!(host.stop(&chat).await.cancelled);
    host.held_then_withdrawn().await;
    assert_eq!(node.updates(), 0, "during a fix");
    checks.works(MODEL);
    run.succeeds();
    waits::until("the update", TIMING.timeout(), || node.updates() == 1).await;
    let updated = |s: &HostSnapshot| {
        let done = |p: &Resolved| p.version.as_deref() == Some(NEW);
        node.program().as_ref().is_some_and(done) && s.runtime.agent.is_some()
    };
    host.wait_snap("the update is over", updated).await;
    host.shutdown().await;
}
