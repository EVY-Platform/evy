//! What EVY does for an agent that does not work: which fix it makes of a copy, by who installed it and
//! whether an update of it is pending.

use evy_contracts::installs::Source;
use evy_contracts::parts::FixKind;
use evy_host::deps::provider::Resolved;
use evy_host::runtime::fake::FakeOpen;

use super::fixes::{STOP, choices, failed, fixed, line, record, texts};
use super::tools::pending::put_back;
use super::tools::{Computer, NEW, OLD};
use super::*;

/// What becomes of a start that a test fails, as its part's failure says it.
const NO_START: &str = "starting Pi: scripted start failure";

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
