//! What ends a fix that would go on for ever, and what waits for one.

use evy_contracts::installs::{ToolActivity, ToolView};
use evy_host::deps::fake::FakeTool;
use evy_host::engine::ToolNeed;
use tokio::sync::Notify;

use super::asked::{Chrome, needs_chrome, paused_for_the_fix};
use super::*;
use crate::parts::limit;
use crate::settings::limited;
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

/// Whether EVY began the update of `tool`. It stops the agent for it first.
fn updates(host: &Host, tool: &FakeTool) -> bool {
    let begun = |tool: &ToolView| matches!(tool.activity, ToolActivity::Updating { .. });
    host.snap().tools.iter().any(begun) || tool.updates() > 0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_of_evys_own_waits_for_a_pause_a_question_and_a_fix() {
    for asks in [true, false] {
        let computer = Computer::new();
        let node = computer.tool("node");
        node.publish(NEW);
        computer.host.fakes.pi.hold_turns().unwrap();
        let mut bench = Bench::new(&[]);
        let chrome = Arc::new(Chrome::default());
        let mut opts = Opts::default();
        opts.hooks.needs = vec![needs_chrome(&bench, &chrome)];
        let mut host = computer.start_with(opts).await;

        let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
        if asks {
            // It is let through, and no result comes back.
            let reply = hook.check("write", call("workspace_write")).await;
            assert!(allowed(&reply), "{reply}");
        }
        let reply = hook.check("page", call("public_page")).await;
        assert!(denied(&reply, reason("paused")), "{reply}");
        host.paused(&chat).await;
        let run = bench.run().await;
        host.checked(Host::first_check).await;
        assert!(!updates(&host, node), "during a pause and a fix");
        chrome.is_there();
        if asks {
            run.succeeds();
            host.unsure().await;
            // Every part may work by now: then only the task is in the message's way.
            host.joins_then_withdrawn().await;
            assert!(!updates(&host, node), "during a question");
            assert!(host.stop(&chat).await.cancelled);
        } else {
            assert!(host.stop(&chat).await.cancelled);
            // The agent is back, and nothing but the fix is left to wait for.
            host.wait_ready(RuntimeKind::Pi).await;
            host.press(&host.snap().messages[0], "nothing");
            host.wait_logged("came too late: nothing").await;
            assert!(!updates(&host, node), "during a fix");
            run.succeeds();
        }
        host.updated("node").await;
        host.wait_ready(RuntimeKind::Pi).await;
        host.shutdown().await;
    }
}

/// The task is not in hand before every part works, and nothing is left to do for the one that failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_of_evys_own_waits_for_a_question_of_the_last_run() {
    let computer = Computer::new();
    let node = computer.tool("node");
    node.publish(NEW);
    computer.host.fakes.pi.hold_turns().unwrap();
    let bench = Bench::new(&[]);
    let opts = || Opts {
        checks: Some(bench.checks.clone()),
        ..Opts::default()
    };
    let mut host = computer.start_with(opts()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(allowed(&reply), "{reply}");
    bench.break_part(&host, MODEL);
    host.paused(&chat).await;
    let question = host.unsure().await;
    host.shutdown().await;

    let mut host = computer.start_broken(opts()).await;
    host.offers(&["try_again"]).await;
    assert_eq!(host.unsure().await, question);
    host.checked(Host::first_check).await;
    host.held_then_withdrawn().await;
    assert!(!updates(&host, node), "during a question");
    host.press(&question, "skip");
    host.updated("node").await;
    host.shutdown().await;
}

/// What a tool needs, whose check never ends.
#[derive(Debug)]
struct Hangs {
    /// Notified as a check begins.
    begins: Arc<Notify>,
}

#[async_trait]
impl ToolNeed for Hangs {
    fn missing(&self) -> Option<String> {
        Some("Chrome is not installed".to_owned())
    }

    async fn check(&self) -> Result<(), String> {
        self.begins.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_check_of_what_a_tool_needs_that_never_ends_is_a_failed_one() {
    let mut bench = Bench::new(&[]);
    let begins = Arc::new(Notify::new());
    let mut need = needs_chrome(&bench, &Arc::default());
    need.need = Arc::new(Hangs {
        begins: begins.clone(),
    });
    let mut opts = limited(PI, bench.opts());
    opts.hooks.needs = vec![need];
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let mut host = bench.ready_with(opts).await;
    let chat = paused_for_the_fix(&mut host).await;
    // Pi has started again for the task, and its own check has ended.
    host.wait_snap("Pi works", |s| {
        s.blocked.is_none() && s.runtime.agent.is_some()
    })
    .await;
    bench.run().await.succeeds();
    timeout(TIMING.timeout(), begins.notified()).await.unwrap();
    host.clock.advance(limit(PI));
    let told = host.offers(&["try_again"]).await;
    let late = failed(&REPAIR_TEXT.reasons.late);
    assert_eq!(record(&told), [line(FixKind::Install, &late)]);
    assert_eq!(host.finish(&chat).await.error.as_ref(), Some(&told.text));
    bench.end(host).await;
}
