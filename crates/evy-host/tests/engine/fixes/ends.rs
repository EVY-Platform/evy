//! The fixes that are made by something else than the runner: a launch of the agent, the manager of the
//! tools, a switch. And those that are not made.

use evy_contracts::installs::{Source, ToolAction, ToolActivity};
use evy_host::deps::fake::FakeTool;
use evy_host::engine::Need;

use super::asked::{Chrome, needs_chrome, paused_for_the_fix};
use super::*;

/// The Ollama of the computer, whose manager EVY's host has.
fn managed(bench: &Bench) -> (Arc<FakeTool>, Opts) {
    let ollama = FakeTool::new("ollama");
    ollama.publish("1.0.0");
    let opts = with_tools(bench, &[&ollama]);
    start::ran_before(&bench.fixture);
    (ollama, opts)
}

pub(super) fn with_tools(bench: &Bench, tools: &[&Arc<FakeTool>]) -> Opts {
    let dir = bench.fixture.dir.parent().unwrap();
    let tools: Vec<Arc<FakeTool>> = tools.iter().map(|tool| (*tool).clone()).collect();
    let manager = FakeTool::manager(dir, &tools).unwrap();
    Opts {
        tools: Some(Arc::new(manager)),
        ..bench.opts()
    }
}

/// I ask for the Hermes that the computer does not use.
fn install_hermes() -> Command {
    Command::ChangeTool {
        tool: "hermes".to_owned(),
        action: ToolAction::Install,
    }
}

#[tokio::test]
async fn a_fix_that_does_not_apply_is_skipped_unspent_and_changes_nothing() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::StartAgain)]);
    let reason = "it is there".to_owned();
    bench.add(OLLAMA, FixKind::Install, Applies::Skip(reason.clone()));
    bench.checks.breaks(OLLAMA);
    let (ollama, opts) = managed(&bench);
    let mut host = bench.start_with(opts);
    let checks = bench.checks.count(OLLAMA);
    let run = bench.run_of(OLLAMA, FixKind::StartAgain).await;
    assert!(bench.checks.count(OLLAMA) <= checks + 1, "no check follows");
    let message = host.offers(&[STOP]).await;
    let skipped = fill(&texts().record.skipped, &[("reason", &reason)]);
    assert_eq!(record(&message), [line(FixKind::Install, &skipped)]);
    run.succeeds();
    let told = host.offers(&["try_again"]).await;
    let tried = named(&of_kind(FixKind::StartAgain).did, "Ollama");
    let tried = fill(&texts().tried, &[("tried", &tried)]);
    assert!(told.text.ends_with(&tried), "{}", told.text);
    assert_eq!(ollama.installs(), 0);
    bench.end(host).await;
}

#[tokio::test]
async fn a_handler_can_end_at_tell_me_at_once_and_changes_nothing() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::StartAgain)]);
    let why = "Ollama is on another computer".to_owned();
    bench.add(OLLAMA, FixKind::Install, Applies::TellMe(why.clone()));
    bench.checks.breaks(OLLAMA);
    let (ollama, opts) = managed(&bench);
    let mut host = bench.start_with(opts);
    let message = host.offers(&["try_again"]).await;
    assert_eq!(message.text, fill(&texts().told, &[("trouble", &why)]));
    host.held_then_withdrawn().await;
    assert_eq!(ollama.installs(), 0);
    bench.end(host).await;
}

#[tokio::test]
async fn an_install_for_a_fix_goes_through_the_queue_of_the_tools() {
    let mut bench = Bench::new(&[]);
    let install = |kind| (OLLAMA, kind, FixHandler::Tool("ollama".to_owned()));
    bench.handlers = [FixKind::Install, FixKind::Reinstall].map(install).into();
    bench.checks.breaks(OLLAMA);
    let (ollama, opts) = managed(&bench);
    ollama.fail_next_install("the disk is full");
    let gate = ollama.hold_next_install();
    let mut host = bench.start_with(opts);
    let step = |m: &EvyMessage| {
        m.progress
            .as_ref()
            .is_some_and(|p| p.ends_with("installing it"))
    };
    host.fix("the step of the installer", step).await;
    let (checks, second) = (bench.checks.clone(), ollama.hold_next_install());
    gate.notify_one();
    wait_until("the second install", || ollama.installs() == 2).await;
    let message = host.fix("the step of the second", step).await;
    assert!(record(&message)[0].contains("the disk is full"));
    checks.works(OLLAMA);
    second.notify_one();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Reinstall, "Ollama"));
    assert_eq!(ollama.program().unwrap().source, Source::InstalledByEvy);
    bench.end(host).await;
}

#[tokio::test]
async fn other_agent_is_judged_by_the_agent_in_use_and_the_failed_one_keeps_its_reason() {
    let mut bench = Bench::new(&[(PI, FixKind::OtherAgent)]);
    let fakes = bench.fixture.fakes.clone();
    fakes.pi.fail_next_starts(1);
    let mut host = bench.start();
    let run = bench.run_of(PI, FixKind::OtherAgent).await;
    let reason = host.offers(&[STOP]).await.text;
    assert!(reason.contains("scripted start failure"), "{reason}");
    fakes.hermes.hold_check().unwrap();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    run.succeeds();
    host.wait_snap("Hermes is checked", |s| {
        s.runtime.kind == RuntimeKind::Hermes && s.runtime.agent.is_some()
    })
    .await;
    assert_eq!(
        choices(&fixes_in(&host.snap())[0]),
        [STOP],
        "not judged yet"
    );
    fakes.hermes.release_check().unwrap();
    let message = host.fixed().await.text;
    assert!(message.contains("scripted start failure"), "{message}");
    assert!(message.ends_with("EVY changed to Hermes."), "{message}");
    host.wait_ready(RuntimeKind::Hermes).await;
    bench.end(host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_that_does_not_fit_is_reinstalled_by_the_runner() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    pi.installed_by_evy();
    pi.speak_other_protocol_on_next_starts(1);
    let mut host = bench.ready().await;
    assert_eq!([pi.condemns(), pi.prepares(), pi.starts()], [1, 2, 2]);
    let message = host.fixed().await;
    assert_eq!(message.text, fixed(FixKind::Reinstall, "Pi"));
    let expected = [line(FixKind::Install, &texts().record.not_available)];
    assert_eq!(record(&message), expected);
    bench.end(host).await;
}

/// Its reinstall brings one that fits and does not start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_that_breaks_during_its_own_fix_fails_that_step() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    pi.installed_by_evy();
    pi.speak_other_protocol_on_next_starts(1);
    let first = pi.hold_next_prepare();
    let mut host = bench.start();
    wait_until("the first install", || pi.prepares() == 1).await;
    let second = pi.hold_next_prepare();
    first.notify_one();
    wait_until("the second install", || pi.prepares() == 2).await;
    pi.fail_next_starts(1);
    second.notify_one();
    let again = host.offers(&["try_again"]).await;
    let how = record(&again);
    assert!(how[1].starts_with("reinstall: tried, and "), "{how:?}");
    assert!(how[1].contains("scripted start failure"), "{how:?}");
    assert_eq!([pi.condemns(), pi.starts()], [1, 2]);

    // Nothing but another look is left, and it helps.
    host.press(&again, "try_again");
    assert_eq!(host.fixed().await.text, named(&texts().works_again, "Pi"));
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

/// EVY has not begun it, so it says nothing.
#[tokio::test]
async fn a_fix_that_waits_for_another_install_is_not_silent() {
    let mut bench = Bench::new(&[]);
    let install = FixHandler::Tool("ollama".to_owned());
    bench.handlers = vec![(OLLAMA, FixKind::Install, install)];
    let (ollama, hermes) = (FakeTool::new("ollama"), FakeTool::new("hermes"));
    for tool in [&ollama, &hermes] {
        tool.publish("1.0.0");
    }
    start::ran_before(&bench.fixture);
    let mut host = bench
        .ready_with(with_tools(&bench, &[&ollama, &hermes]))
        .await;
    let gate = hermes.hold_next_install();
    host.send(install_hermes());
    wait_until("my install", || hermes.installs() == 1).await;
    bench.break_part(&host, OLLAMA);
    host.offers(&[STOP]).await;
    let limit = Settings::defaults().engine().fixes.silent_timeout;
    for _ in 0..2 {
        host.clock.advance(limit * 3 / 4);
        host.held_then_withdrawn().await;
    }
    assert_eq!(record(&fixes_in(&host.snap())[0]), [""; 0]);
    assert_eq!(ollama.installs(), 0);
    bench.checks.works(OLLAMA);
    gate.notify_one();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Ollama"));
    assert_eq!(ollama.installs(), 1);
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_joins_my_install_of_the_same_tool() {
    let bench = Bench::new(&[]);
    let chrome = Arc::new(Chrome::default());
    let hermes = FakeTool::new("hermes");
    hermes.publish("1.0.0");
    let mut opts = with_tools(&bench, &[&hermes]);
    opts.hooks.needs = vec![Need {
        handler: FixHandler::Tool("hermes".to_owned()),
        ..needs_chrome(&bench, &chrome)
    }];
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let mut host = bench.ready_with(opts).await;
    let gate = hermes.hold_next_install();
    host.send(install_hermes());
    wait_until("my install", || hermes.installs() == 1).await;
    let chat = paused_for_the_fix(&mut host).await;
    host.offers(&[STOP]).await;
    chrome.is_there();
    gate.notify_one();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    assert_eq!(hermes.installs(), 1);
    host.goes_on(&chat).await;
    assert!(host.stop(&chat).await.cancelled);
    bench.end(host).await;
}

#[tokio::test]
async fn a_tool_i_stopped_is_not_installed_for_another_that_needs_it() {
    let bench = Bench::new(&[]);
    let chrome = Arc::new(Chrome::default());
    let hermes = FakeTool::new("hermes");
    hermes.publish("1.0.0");
    let mut opts = with_tools(&bench, &[&hermes]);
    let page = Need {
        handler: FixHandler::Tool("hermes".to_owned()),
        ..needs_chrome(&bench, &chrome)
    };
    let first = Need {
        tool: "another".to_owned(),
        ..page.clone()
    };
    opts.hooks.needs = vec![first, page];
    let kept = bench.stopped_before("hermes");
    let mut host = bench.ready_with(opts).await;
    host.offers(&["go_on"]).await;
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    hook.check("page", call("public_page")).await;
    bench.fixture.fakes.pi.release_turns().unwrap();
    let ended = host.finish(&chat).await.error.expect("it is refused");
    assert!(
        ended.starts_with("I stopped the install of Chrome."),
        "{ended}"
    );
    assert_eq!((hermes.installs(), bench.holds()), (0, kept));
    bench.end(host).await;
}

/// It may still change what the other install needs.
#[tokio::test]
async fn my_install_waits_for_a_stopped_one_that_still_runs() {
    let mut bench = Bench::new(&[(MODEL, FixKind::DownloadAgain)]);
    let hermes = FakeTool::new("hermes");
    hermes.publish("1.0.0");
    let mut host = bench.ready_with(with_tools(&bench, &[&hermes])).await;
    bench.break_part(&host, MODEL);
    let _run = bench.run().await;
    *bench.left.lock().unwrap() = vec!["curl (4121)".to_owned()];
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    host.fix("it is stopping", |m| m.buttons.is_empty()).await;
    host.send(install_hermes());
    host.held_then_withdrawn().await;
    assert_eq!(host.snap().tools[0].activity, ToolActivity::Waiting);
    bench.left.lock().unwrap().clear();
    host.look_now();
    wait_until("my install", || hermes.installs() == 1).await;
    host.offers(&["go_on"]).await;
    bench.end(host).await;
}

/// Pages need the tool too, and it is installed once.
#[tokio::test]
async fn an_install_that_two_fixes_wait_for_tells_both_how_it_ended() {
    let mut bench = Bench::new(&[]);
    let install = FixHandler::Tool("ollama".to_owned());
    bench.handlers = vec![(OLLAMA, FixKind::Install, install.clone())];
    let (ollama, mut opts) = managed(&bench);
    let chrome = Arc::new(Chrome::default());
    opts.hooks.needs = vec![Need {
        handler: install,
        ..needs_chrome(&bench, &chrome)
    }];
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let mut host = bench.ready_with(opts).await;
    let gate = ollama.hold_next_install();
    ollama.fail_next_install("the disk is full");
    let chat = paused_for_the_fix(&mut host).await;
    wait_until("the install", || ollama.installs() == 1).await;
    bench.break_part(&host, OLLAMA);
    let both = |s: &HostSnapshot| fixes_in(s).iter().filter(|m| choices(m) == [STOP]).count() == 2;
    host.wait_snap("both wait for it", both).await;
    gate.notify_one();
    let snap = host
        .wait_snap("both ended", |s| {
            let told = fixes_in(s);
            told.len() == 2 && told.iter().all(|m| choices(m) == ["try_again"])
        })
        .await;
    for message in fixes_in(&snap) {
        let how = record(&message)[0].clone();
        assert!(how.contains("the disk is full"), "{how}");
    }
    assert_eq!(ollama.installs(), 1);
    host.stop(&chat).await;
    bench.end(host).await;
}

/// My click in the Tools panel is my consent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_i_ask_for_myself_ends_the_hold_of_what_i_stopped() {
    let bench = Bench::new(&[]);
    let hermes = FakeTool::new("hermes");
    hermes.publish("1.0.0");
    bench.stopped_before("hermes");
    let mut host = bench.ready_with(with_tools(&bench, &[&hermes])).await;
    host.offers(&["go_on"]).await;
    host.send(install_hermes());
    host.fixed().await;
    assert_eq!((hermes.installs(), bench.holds()), (1, json!([])));
    host.switch(RuntimeKind::Hermes).await;
    bench.end(host).await;
}
