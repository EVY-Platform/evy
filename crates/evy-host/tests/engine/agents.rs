//! What EVY does for an agent that does not work: which fix it makes of a copy, by who installed it and
//! whether an update of it is pending.

use evy_contracts::installs::Source;
use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::parts::{Blocked, FixKind, REPAIR_TEXT};
use evy_host::api::{SwitchStep, TurnStage};
use evy_host::config::Settings;
use evy_host::deps::provider::Resolved;
use evy_host::engine::FixHandler;
use evy_host::runtime::fake::{FakeAdapter, FakeOpen};
use evy_test_support::processes::kill;

use super::fixes::{STOP, choices, failed, fixed, fixes_in, line, record, texts};
use super::pausing::started;
use super::tools::pending::{accepted, back_to_old, put_back};
use super::tools::{Computer, NEW, OLD};
use super::*;

/// What becomes of a start that a test fails, as its part's failure says it.
const NO_START: &str = "starting Pi: scripted start failure";

/// EVY stays on the agent that a test breaks, and tells of it: no other stands in.
pub(super) fn one_agent() -> EngineHooks {
    let stays = |kind| (PartId::agent(kind), FixKind::OtherAgent, FixHandler::TellMe);
    EngineHooks {
        fixes: RuntimeKind::ALL.map(stays).into(),
        ..EngineHooks::default()
    }
}

/// The line of a fix that was passed over because of `why`.
fn skipped(kind: FixKind, why: &str) -> String {
    line(kind, &fill(&texts().record.skipped, &[("reason", why)]))
}

fn not_evys(program: &Path) -> String {
    let program = program.display().to_string();
    fill(&texts().record.not_evys, &[("program", &program)])
}

/// The program that is the agent of `fakes`' Pi.
fn pi_acp(source: Source) -> Resolved {
    Resolved {
        tool: "pi-acp".to_owned(),
        program: "/home/.local/bin/pi-acp".into(),
        version: Some("0.0.36".to_owned()),
        source,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_update_is_put_back_and_never_reinstalled() {
    let computer = Computer::new();
    let (pi, adapter) = (&computer.host.fakes.pi, computer.tool("pi-acp"));
    // EVY installed it, so that is not what keeps it from another install.
    adapter.put(OLD, Source::InstalledByEvy);
    adapter.publish(NEW);
    let mut host = computer.start().await;
    // The copy put back does not work either.
    pi.end_check_as(&[FakeOpen::Die, FakeOpen::Die]);
    host.first_check();
    let told = host.offers(&["try_again"]).await;
    let tried = record(&told);
    assert_eq!(
        tried[1],
        skipped(FixKind::Reinstall, "its last update is not checked yet")
    );
    assert!(tried[2].starts_with("put_back: tried, and "), "{tried:?}");
    assert_eq!(adapter.settled(), [put_back()]);
    // Nor once EVY gave up.
    host.checked(|host| host.send(Command::CheckTools)).await;
    let still = host.offers(&["try_again"]).await;
    assert_eq!((&still.id, record(&still)), (&told.id, tried));
    assert_eq!((pi.condemns(), adapter.installs()), (0, 0));
    host.shutdown().await;
}

/// The first install of a release that does not work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_this_host_installed_with_nothing_pending_is_reinstalled_then_replaced() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.take_away();
    pi.fail_next_starts(2);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let told = host.offers(&["try_again"]).await;
    let no_update = &texts().record.no_update;
    let expected = [
        line(FixKind::Install, &texts().record.not_available),
        line(FixKind::Reinstall, &failed(NO_START)),
        skipped(FixKind::PutBack, no_update),
    ];
    assert_eq!(record(&told)[..3], expected);
    assert_eq!([pi.condemns(), pi.prepares(), pi.starts()], [1, 2, 2]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_i_installed_goes_straight_to_the_other_agent() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mine = pi_acp(Source::Found);
    pi.run_from(mine.clone());
    pi.fail_next_starts(1);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let told = host.offers(&["try_again"]).await;
    let expected = [
        line(FixKind::Install, &texts().record.not_available),
        skipped(FixKind::Reinstall, &not_evys(&mine.program)),
        skipped(FixKind::PutBack, &texts().record.no_update),
    ];
    assert_eq!(record(&told)[..3], expected);
    assert_eq!([pi.condemns(), pi.starts()], [0, 1]);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Each EVY knows only what it installed itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_another_host_installed_is_not_reinstalled() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.run_from(pi_acp(Source::InstalledByEvy));
    let mut host = fixture.ready().await;
    host.shutdown().await;

    let copy = pi_acp(Source::Found);
    pi.run_from(copy.clone());
    pi.fail_next_starts(1);
    let other = fixture.dir.with_file_name("another");
    let mut host = Host::start(&other, &fixture.fakes, Opts::default());
    let told = host.offers(&["try_again"]).await;
    let expected = skipped(FixKind::Reinstall, &not_evys(&copy.program));
    assert_eq!(record(&told)[1], expected);
    assert_eq!(pi.condemns(), 0);
    host.shutdown().await;
    assert_intact(&other);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spent_reinstall_is_not_repeated_after_a_restart_and_try_again_runs_it() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.installed_by_evy();
    pi.fail_next_starts(4);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let told = host.offers(&["try_again"]).await;
    assert_eq!([pi.condemns(), pi.starts()], [1, 2]);
    host.shutdown().await;

    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_snap("Pi failed again", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    let again = host.offers(&["try_again"]).await;
    assert_eq!((&again.id, record(&again)), (&told.id, record(&told)));
    assert_eq!([pi.condemns(), pi.starts()], [1, 3]);

    host.press(&again, "try_again");
    assert_eq!(host.fixed().await.text, fixed(FixKind::Reinstall, "Pi"));
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!([pi.condemns(), pi.starts()], [2, 5]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fix_i_stopped_ends_the_order_and_survives_a_restart() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    pi.installed_by_evy();
    let mut host = fixture.ready().await;
    let restart = pi.hold_next_prepare();
    pi.fail_next_starts(1);
    host.send(Command::RestartRuntime);
    wait_until("the restart", || pi.prepares() == 2).await;
    let _install = pi.hold_next_prepare();
    restart.notify_one();
    wait_until("the other install", || pi.condemns() == 1).await;
    let message = host
        .fix("it can be stopped", |m| choices(m).contains(&STOP))
        .await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    let starts = pi.starts();
    host.shutdown().await;
    drop(host);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let still = host.offers(&["go_on"]).await;
    assert_eq!((&still.id, &still.text), (&held.id, &held.text));
    host.wait_snap("Pi failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert_eq!(host.snap().runtime.kind, RuntimeKind::Pi);
    assert_eq!((pi.condemns(), pi.starts()), (1, starts));
    assert_eq!([hermes.prepares(), hermes.starts()], [0, 0]);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Before the running agent is stopped for it, and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_target_of_a_switch_is_reinstalled_by_a_fix_that_i_can_stop() {
    for starts in [0, 1] {
        let fixture = HostFixture::new();
        let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
        let mut host = fixture.ready_on(RuntimeKind::Hermes).await;
        pi.installed_by_evy();
        if starts == 0 {
            pi.run_version("0.0.8");
        }
        pi.speak_other_protocol_on_next_starts(starts);
        let first = pi.hold_next_prepare();
        host.send(Command::SwitchRuntime(RuntimeKind::Pi));
        wait_until("the preparation", || pi.prepares() == 1).await;
        let _install = pi.hold_next_prepare();
        first.notify_one();
        wait_until("the install", || pi.prepares() == 2).await;
        let message = host.offers(&[STOP]).await;
        assert!(
            message.text.starts_with("Pi is not working: "),
            "{message:?}"
        );
        host.press(&message, STOP);
        host.offers(&["go_on"]).await;
        let snap = host
            .wait_snap("on Hermes", |s| {
                s.runtime.kind == RuntimeKind::Hermes && s.blocked.is_none()
            })
            .await;
        let error = snap.switch.unwrap().error.unwrap();
        assert!(error.contains("I stopped its install"), "{error}");
        assert_eq!([pi.condemns(), pi.starts()], [1, starts]);
        assert_eq!(hermes.starts(), 1 + starts);
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// EVY may change to the other agent, and gives up on one that stops at once.
fn two_agents() -> Opts {
    Opts {
        hooks: EngineHooks {
            restart_backoff: Some(Vec::new()),
            ..EngineHooks::default()
        },
        ..Opts::default()
    }
}

/// The open message that another agent stands in for mine.
fn notice(snap: &HostSnapshot) -> Option<&EvyMessage> {
    let mut messages = snap.messages.iter();
    messages.find(|m| m.kind == MessageKind::Notice && m.subject == "standing_in")
}

/// What it says when Pi does not work for `reason`.
fn stands_in_text(reason: &str) -> String {
    let values = [("agent", "Pi"), ("other", "Hermes"), ("reason", reason)];
    fill(&REPAIR_TEXT.stand_in.notice, &values)
}

fn is_back(version: &str) -> String {
    let values = [("version", version), ("agent", "Pi")];
    fill(&REPAIR_TEXT.stand_in.back, &values)
}

impl Host {
    /// Hermes stands in for Pi, and works.
    async fn on_hermes(&mut self) -> HostSnapshot {
        self.wait_snap("Hermes stands in", |s| {
            let other = s.standing_in.as_ref().map(|other| other.agent);
            other == Some(RuntimeKind::Hermes)
                && s.runtime.kind == RuntimeKind::Hermes
                && s.blocked.is_none()
                && notice(s).is_some_and(|m| m.progress.is_none())
                && s.messages.iter().all(|m| m.kind != MessageKind::Fix)
        })
        .await
    }

    /// EVY is back on Pi, and says so with `text`.
    async fn back_on_pi(&mut self, text: &str) {
        let says = |e: &Event| matches!(e, Event::MessageChanged(m) if m.text == text);
        self.wait_event(says).await;
        let snap = self.wait_ready(RuntimeKind::Pi).await;
        assert_eq!((notice(&snap), &snap.standing_in), (None, &None));
        assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    }

    fn try_mine(&self) {
        let message = notice(&self.snap()).unwrap().clone();
        self.press(&message, "try_mine");
    }
}

/// A host whose Pi did not start, so that Hermes stands in.
async fn standing_in(fixture: &HostFixture) -> Host {
    fixture.fakes.pi.fail_next_starts(1);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
    host.on_hermes().await;
    host
}

/// [`standing_in`] on a computer with tools, where the hook of Pi's next `starts` does not attach.
pub(super) async fn standing_in_with_tools(computer: &Computer, starts: usize) -> Host {
    let opens = vec![FakeOpen::Die; starts];
    computer.host.fakes.pi.end_check_as(&opens);
    let mut host = Box::pin(computer.start_broken(two_agents())).await;
    host.on_hermes().await;
    host
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evy_runs_on_the_other_agent_and_my_choice_stays() {
    let fixture = HostFixture::new();
    let mut host = standing_in(&fixture).await;
    let snap = host.snap();
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Pi));
    let said = notice(&snap).unwrap();
    assert_eq!(said.text, stands_in_text(NO_START));
    let labels: Vec<&str> = said.buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["Try Pi again"]);
    let status = snap.standing_in.unwrap().status(snap.selected_runtime);
    assert_eq!(status, "EVY is running on Hermes until Pi works again.");
    let reply = host.prompt(None, &FX.prompts.greeting).await;
    assert!(reply.error.is_none(), "{reply:?}");
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_agent_is_installed_without_asking_when_missing() {
    let fixture = HostFixture::new();
    fixture.fakes.hermes.take_away();
    let mut host = standing_in(&fixture).await;
    let installed = host.store.installed_program("hermes").unwrap().unwrap();
    assert_eq!(installed.source, Source::InstalledByEvy);
    assert_eq!(fixture.fakes.hermes.prepares(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_paused_task_starts_again_on_the_other_agent_and_asks_for_every_permission() {
    let opts = Opts {
        intent: scripted_intent(),
        ..two_agents()
    };
    let (fixture, mut host) = Box::pin(approval_host(opts)).await;
    let Fakes { pi, hermes } = &fixture.fakes;
    hermes.hold_turns().unwrap();
    let chat = (host.streaming_request(&FX.approvals.intents["taxes"]))
        .await
        .0;
    kill(pi.agent_pid().unwrap());
    host.on_hermes().await;
    host.goes_on(&chat).await;
    let said = host.said_in(&chat).await;
    assert!(said.contains(&REPAIR_TEXT.paused.again), "{said:?}");
    // My request covers it, and does not count any more.
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    host.asks_about(&hook, "taxly_page").await;
    assert_eq!(hermes.prompted().len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    // Hermes was not asked for the chat that Pi had.
    let log = std::fs::read_to_string(DataLayout::new(&fixture.dir).host_log()).unwrap();
    assert!(!log.contains("starting the task again"), "{log}");
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_agent_is_still_in_use_after_a_restart() {
    let fixture = HostFixture::new();
    let mut host = standing_in(&fixture).await;
    let said = notice(&host.snap()).unwrap().clone();
    host.shutdown().await;
    drop(host);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
    let snap = host.on_hermes().await;
    assert_eq!(notice(&snap), Some(&said));
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    let Fakes { pi, hermes } = &fixture.fakes;
    assert_eq!([pi.starts(), hermes.starts()], [1, 2]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fixs_switch_leaves_drain_with_the_task_paused_and_restarts_it_at_commit() {
    let (fixture, mut host) = Box::pin(approval_host(two_agents())).await;
    let Fakes { pi, hermes } = &fixture.fakes;
    hermes.hold_turns().unwrap();
    hermes.hold_check().unwrap();
    let chat = host.streaming(&FX.prompts.greeting).await.0;
    kill(pi.agent_pid().unwrap());
    let snap = host
        .wait_snap("Hermes runs", |s| {
            s.switch.is_none() && s.standing_in.is_some() && s.runtime.agent.is_some()
        })
        .await;
    // The switch is over, and the task waits for the check of Hermes.
    let task = snap.active_turn.unwrap();
    assert_eq!(
        (task.stage, task.runtime),
        (TurnStage::Paused, RuntimeKind::Hermes)
    );
    assert_eq!(hermes.prompted(), [""; 0]);
    hermes.release_check().unwrap();
    host.goes_on(&chat).await;
    hermes.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    assert!(reply.error.is_none(), "{reply:?}");
    assert_eq!(host.saved_turns(&chat)[0].runtime, RuntimeKind::Hermes);
    assert_eq!(started(&host), host.turn_ids(&chat), "the same turn");
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_agent_fix_is_judged_by_the_agent_in_use() {
    let fixture = HostFixture::new();
    let Fakes { pi, hermes } = &fixture.fakes;
    pi.fail_next_starts(1);
    hermes.hold_check().unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
    let snap = host
        .wait_snap("Hermes is checked", |s| {
            s.runtime.kind == RuntimeKind::Hermes && s.runtime.agent.is_some()
        })
        .await;
    assert_eq!(notice(&snap), None, "not judged yet");
    assert_eq!(choices(&fixes_in(&snap)[0]), [STOP]);
    hermes.release_check().unwrap();
    let message = host.fixed().await;
    assert!(
        message.text.ends_with("EVY changed to Hermes."),
        "{message:?}"
    );
    host.on_hermes().await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evy_returns_when_a_newer_release_passes_and_nothing_runs() {
    let computer = Computer::new();
    let Fakes { pi, hermes } = &computer.host.fakes;
    let mut host = standing_in_with_tools(&computer, 1).await;
    hermes.hold_turns().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    computer.tool("pi").publish(NEW);
    host.checked(Host::first_check).await;
    assert_eq!((computer.tool("pi").updates(), pi.starts()), (0, 1));

    hermes.release_turns().unwrap();
    host.finish(&chat).await;
    host.back_on_pi(&is_back("Pi 2.0.0")).await;
    assert_eq!(computer.tool("pi").settled(), [accepted()]);
    // It was tried beside Hermes first.
    assert_eq!((pi.starts(), hermes.starts()), (3, 1));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evy_returns_when_the_same_version_passes_again_and_writes_no_choice() {
    let computer = Computer::new();
    let mut host = standing_in_with_tools(&computer, 1).await;
    // What is there stays there, so nothing writes it.
    let choice = settings_keys::selected_runtime();
    host.store.set_setting(choice, "hermes").unwrap();
    host.first_check();
    host.back_on_pi(&is_back("Pi 1.0.0")).await;
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Hermes));
    assert_eq!(computer.tool("pi").updates(), 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_pi_again_rechecks_and_the_button_closes_when_i_change_agent() {
    let computer = Computer::new();
    let pi = &computer.host.fakes.pi;
    let mut host = standing_in_with_tools(&computer, 1).await;
    pi.fail_next_starts(1);
    host.try_mine();
    let failed = stands_in_text("scripted start failure");
    host.wait_snap("Pi was tried", |s| {
        notice(s).is_some_and(|m| m.text == failed && m.progress.is_none())
    })
    .await;
    assert_eq!(pi.starts(), 2);

    let old = notice(&host.snap()).unwrap().clone();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("my choice", |s| notice(s).is_none()).await;
    host.press(&old, "try_mine");
    host.checked(|host| host.send(Command::CheckTools)).await;
    assert_eq!(pi.starts(), 2);
    host.shutdown().await;
    drop(host);

    // It works, on the button and when I pick my own agent.
    for pick in [false, true] {
        let computer = Computer::new();
        let mut host = standing_in_with_tools(&computer, 1).await;
        if pick {
            host.send(Command::SwitchRuntime(RuntimeKind::Pi));
        } else {
            host.try_mine();
        }
        host.back_on_pi(&is_back("Pi 1.0.0")).await;
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_release_that_fails_is_put_back_and_evy_stays() {
    let computer = Computer::new();
    let Fakes { pi, hermes } = &computer.host.fakes;
    let mut host = standing_in_with_tools(&computer, 2).await;
    let tool = computer.tool("pi");
    tool.publish(NEW);
    host.first_check();
    let snap = host
        .wait_snap("the way back", |s| {
            let mut tools = s.tools.iter();
            tools.any(|t| t.tool == "pi" && t.failure == Some(back_to_old("Pi")))
        })
        .await;
    // It is not looked at again before the next check, and that version is not tried again.
    assert!(notice(&snap).is_some_and(|n| n.progress.is_none()));
    let snap = host.on_hermes().await;
    assert_eq!(tool.settled(), [put_back()]);
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    host.checked(|host| {
        host.pass_ms(1);
        host.send(Command::CheckTools);
    })
    .await;
    host.back_on_pi(&is_back("Pi 1.0.0")).await;
    assert_eq!((tool.updates(), hermes.starts()), (1, 1));
    assert_eq!(pi.starts(), 4);
    host.shutdown().await;
}

/// A look that a start of Hermes brings about finds what I installed. EVY keeps it, although the version it
/// gave up on is a later one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_i_put_in_the_place_of_a_broken_one_is_tried_as_it_is() {
    for checks in [false, true] {
        let computer = Computer::new();
        let pi = computer.tool("pi");
        let mut host = standing_in_with_tools(&computer, 1).await;
        pi.put("0.9.0", Source::Found);
        if checks {
            host.first_check();
        } else {
            host.send(Command::RestartRuntime);
        }
        host.back_on_pi(&is_back("Pi 0.9.0")).await;
        assert_eq!(pi.updates(), 0);
        host.shutdown().await;
    }
}

/// I could not switch to Hermes. Its update was tried since, and it works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_passed_its_try_can_stand_in_again() {
    let computer = Computer::new();
    let Fakes { pi, hermes } = &computer.host.fakes;
    let mut host = Box::pin(computer.start_with(two_agents())).await;
    hermes.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_rollback().await;
    computer.hermes().leave_pending(OLD, NEW, Source::Found);
    host.first_check();
    wait_until("Hermes is tried", || {
        !computer.hermes().settled().is_empty()
    })
    .await;
    assert_eq!(computer.hermes().settled(), [accepted()]);
    pi.fail_next_starts(1);
    host.send(Command::RestartRuntime);
    host.on_hermes().await;
    host.shutdown().await;
}

/// Pi can fail before EVY knows of the update that another start left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_fix_of_an_agent_is_passed_over_before_its_tools_were_looked_at() {
    let computer = Computer::new();
    let (tool, Fakes { pi, hermes }) = (computer.tool("pi"), &computer.host.fakes);
    tool.leave_pending(OLD, NEW, Source::Found);
    let look = tool.hold_next_locate();
    pi.end_check_as(&[FakeOpen::Die]);
    let mut host = computer.start_unseen(two_agents());
    host.fix("Pi failed", |_| true).await;
    host.send(Command::CheckPart(PartId::Pi));
    host.wait_event(|e| matches!(e, Event::PartChecked(_)))
        .await;
    look.notify_one();
    let message = host.fixed().await;
    assert_eq!(message.text, back_to_old("Pi"));
    assert_eq!((tool.settled(), hermes.prepares()), (vec![put_back()], 0));
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// Nothing starts on what may be of both versions until I say so. A start of EVY meanwhile ends the way back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_way_back_that_i_stop_waits_until_i_say_so() {
    for quits in [false, true] {
        let computer = Computer::new();
        let Fakes { pi, hermes } = &computer.host.fakes;
        let tool = computer.tool("pi");
        let _never = tool.hold_next_put_back();
        pi.end_check_as(&[FakeOpen::Die]);
        tool.leave_pending(OLD, NEW, Source::Found);
        let mut host = Box::pin(computer.start_broken(two_agents())).await;
        host.wait_snap("the way back", |s| {
            let progress = s.messages.iter().filter_map(|m| m.progress.as_ref());
            progress.into_iter().any(|p| p.contains("putting it back"))
        })
        .await;
        let message = host.offers(&[STOP]).await;
        host.press(&message, STOP);
        let mut held = host.offers(&["go_on"]).await;
        let stopped = "I stopped EVY from putting back";
        assert!(held.text.starts_with(stopped), "{held:?}");
        host.checked(|host| host.send(Command::CheckTools)).await;
        assert_eq!([pi.starts(), hermes.starts()], [1, 0]);
        if quits {
            host.shutdown().await;
            drop(host);
            host = Box::pin(computer.start_broken(two_agents())).await;
            held = host.offers(&["go_on"]).await;
        }
        host.press(&held, "go_on");
        host.wait_ready(RuntimeKind::Pi).await;
        assert_eq!(tool.settled(), [put_back()]);
        assert_eq!(hermes.prepares(), 0);
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn choosing_the_other_agent_myself_makes_it_my_choice() {
    let fixture = HostFixture::new();
    let mut host = standing_in(&fixture).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("it is my choice", |s| {
            s.selected_runtime == RuntimeKind::Hermes && s.standing_in.is_none()
        })
        .await;
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Hermes));
    host.wait_snap("nothing to tell", |s| notice(s).is_none())
        .await;
    assert_eq!(fixture.fakes.hermes.starts(), 1, "it runs on");
    host.shutdown().await;
    drop(host);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
    let snap = host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!((snap.standing_in, snap.messages), (None, vec![]));
    host.shutdown().await;
    fixture.assert_intact();
}

/// Hermes is not installed, does not start or does not attach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_neither_agent_runs_the_message_gives_both_reasons() {
    for fails in ["prepare", "start", "check"] {
        let fixture = HostFixture::new();
        let Fakes { pi, hermes } = &fixture.fakes;
        // EVY goes back to Pi when Hermes does not start.
        pi.fail_next_starts(if fails == "start" { 2 } else { 1 });
        match fails {
            "prepare" => hermes.fail_next_prepare(),
            "start" => hermes.fail_next_starts(1),
            _ => hermes.end_check_as(&[FakeOpen::Die]),
        }
        let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
        let told = host.offers(&["try_again"]).await;
        let both = "EVY can’t run an agent. ";
        assert!(told.text.starts_with(both), "{fails}: {told:?}");
        for reason in [
            "Pi is not working: starting Pi: scripted",
            "Hermes is not working: ",
        ] {
            assert!(told.text.contains(reason), "{fails}: {told:?}");
        }
        assert!(matches!(host.snap().blocked, Some(Blocked::Failed { .. })));
        host.press(&told, "try_again");
        host.wait_snap("an agent works", |s| s.blocked.is_none())
            .await;
        host.shutdown().await;
        fixture.assert_intact();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_change_to_the_other_agent_can_be_stopped_at_each_step() {
    for step in [SwitchStep::Prepare, SwitchStep::Start] {
        let fixture = HostFixture::new();
        let Fakes { pi, hermes } = &fixture.fakes;
        pi.fail_next_starts(2);
        let gate = match step {
            SwitchStep::Prepare => hermes.hold_next_prepare(),
            _ => pi.hold_next_stop(),
        };
        let mut host = Host::start(&fixture.dir, &fixture.fakes, two_agents());
        let at = |s: &HostSnapshot| s.switch.as_ref().is_some_and(|s| s.step == step);
        host.wait_snap("the step", at).await;
        let message = host.offers(&[STOP]).await;
        host.press(&message, STOP);
        gate.notify_one();
        let held = host.offers(&["go_on"]).await;
        assert!(held.text.starts_with("I stopped the change"), "{held:?}");
        assert_eq!(hermes.starts(), 0, "{step:?}");
        host.press(&held, "go_on");
        host.on_hermes().await;
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// How long a preparation of these tests may say nothing.
fn quiet_time() -> Duration {
    Settings::defaults().engine().fixes.silent_timeout / 10
}

fn impatient() -> Opts {
    Opts {
        settings: Some(settings::unhurried(|o| {
            o.timing.fixes.silent_timeout = quiet_time();
        })),
        ..two_agents()
    }
}

/// A step of the installer of `agent`, as its preparation reports it.
fn installs(agent: &str, step: &str) -> String {
    format!("installing {agent}: {step}")
}

impl Host {
    async fn wait_preparing(&self, fake: &FakeAdapter) {
        wait_until("it prepares", || fake.prepares() == 1).await;
    }

    /// Why the switch that I asked for ended.
    async fn switch_failed(&mut self) -> String {
        let ended = |s: &HostSnapshot| s.switch.as_ref().is_some_and(|s| s.error.is_some());
        let snap = self.wait_snap("the switch ended", ended).await;
        snap.switch.unwrap().error.unwrap()
    }

    async fn installing(&mut self, step: &str) -> HostSnapshot {
        self.wait_snap(step, |s| s.installing.as_deref() == Some(step))
            .await
    }

    /// The preparation of `fake` that waits installs for more than twice its limit, and says so.
    async fn install_slowly(&mut self, fake: &FakeAdapter, agent: &str) {
        for step in [
            "downloading files",
            "installing dependencies",
            "checking it",
        ] {
            self.clock.advance(quiet_time() * 3 / 4);
            fake.say(&installs(agent, step));
            let snap = self.installing(&installs(agent, step)).await;
            assert_eq!(snap.messages, []);
            assert!(!matches!(snap.blocked, Some(Blocked::Failed { .. })));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_that_reports_progress_is_not_a_broken_agent() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let (first, other) = (pi.hold_next_prepare(), hermes.hold_next_prepare());
    let mut host = Host::start(&fixture.dir, &fixture.fakes, impatient());
    host.wait_preparing(pi).await;
    host.install_slowly(pi, "Pi").await;
    first.notify_one();
    let ready = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(ready.installing, None);
    assert_eq!([pi.prepares(), hermes.prepares()], [1, 0]);

    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_preparing(hermes).await;
    host.install_slowly(hermes, "Hermes").await;
    other.notify_one();
    host.wait_ready(RuntimeKind::Hermes).await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_that_goes_quiet_is_one() {
    let minutes = (quiet_time().as_secs() / 60).to_string();
    let quiet = fill(&texts().record.silent, &[("minutes", &minutes)]);
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let _pi = pi.hold_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, impatient());
    host.wait_preparing(pi).await;
    host.install_slowly(pi, "Pi").await;
    host.clock.advance(quiet_time());
    let snap = host.on_hermes().await;
    assert_eq!(notice(&snap).unwrap().text, stands_in_text(&quiet));
    assert_eq!([pi.starts(), hermes.starts()], [0, 1]);
    host.shutdown().await;

    // The agent I switch to stays the other one, and the one that runs is left alone.
    let fixture = HostFixture::new();
    let _hermes = fixture.fakes.hermes.hold_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, impatient());
    host.wait_ready(RuntimeKind::Pi).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_preparing(&fixture.fakes.hermes).await;
    host.clock.advance(quiet_time());
    let ended = host.switch_failed().await;
    assert_eq!(ended, format!("preparing Hermes: {quiet}"));
    assert_eq!(fixture.fakes.pi.starts(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_i_stop_waits_until_i_say_so() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let _pi = pi.hold_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, impatient());
    host.wait_preparing(pi).await;
    pi.say(&installs("Pi", "checking it"));
    host.installing(&installs("Pi", "checking it")).await;
    host.send(Command::StopInstall);
    let held = host.offers(&["go_on"]).await;
    assert!(
        held.text.starts_with("I stopped the install of Pi."),
        "{held:?}"
    );
    assert_eq!([pi.starts(), hermes.prepares()], [0, 0]);
    host.press(&held, "go_on");
    host.wait_ready(RuntimeKind::Pi).await;

    let _hermes = hermes.hold_next_prepare();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_preparing(hermes).await;
    hermes.say(&installs("Hermes", "checking it"));
    host.installing(&installs("Hermes", "checking it")).await;
    host.send(Command::StopInstall);
    let ended = host.switch_failed().await;
    assert_eq!(ended, "preparing Hermes: I stopped its install");
    assert_eq!([pi.starts(), hermes.starts()], [1, 0]);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Hermes is not in use, and is tried for its update. EVY can be busy with that alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_whose_try_goes_quiet_or_is_stopped_does_not_work() {
    for stops in [false, true] {
        let computer = Computer::new();
        let Fakes { pi, hermes } = &computer.host.fakes;
        (computer.hermes()).leave_pending(OLD, NEW, Source::Found);
        let _never = hermes.hold_next_prepare();
        let mut host = Box::pin(computer.start_with(impatient())).await;
        host.wait_preparing(hermes).await;
        host.install_slowly(hermes, "Hermes").await;
        if stops {
            host.send(Command::StopInstall);
        } else {
            host.clock.advance(quiet_time());
        }
        let text = back_to_old("Hermes");
        host.wait_event(|e| matches!(e, Event::MessageChanged(m) if m.text == text))
            .await;
        assert_eq!(computer.hermes().settled(), [put_back()]);
        assert_eq!(host.snap().installing, None);
        assert_eq!([pi.starts(), hermes.starts()], [1, 0], "Pi runs on");
        host.shutdown().await;
    }
}

/// Hermes stands in for Pi and breaks, so EVY changes to Pi when I have it try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evy_says_that_my_agent_works_only_once_it_passed_its_check() {
    let fixture = HostFixture::new();
    let Fakes { pi, hermes } = &fixture.fakes;
    let mut host = standing_in(&fixture).await;
    hermes.fail_next_starts(usize::MAX);
    kill(hermes.agent_pid().unwrap());
    let told = host.offers(&["try_again"]).await;
    pi.end_check_as(&[FakeOpen::Die]);
    host.press(&told, "try_again");
    wait_until("Pi is started in its place", || pi.starts() == 2).await;
    host.offers(&["try_again"]).await;
    host.send(Command::CheckPart(PartId::Pi));
    host.wait_event(|e| matches!(e, Event::PartChecked(_)))
        .await;
    let says = |e: &Event| matches!(e, Event::MessageChanged(m) if m.text.contains("is back on"));
    let said: Vec<&Event> = host.seen.iter().filter(|e| says(e)).collect();
    assert!(said.is_empty(), "{said:?}");
    host.shutdown().await;
    fixture.assert_intact();
}
