//! Starting, supervising, restarting and shutting down the runtime.

use async_trait::async_trait;
use evy_contracts::ACP;
use evy_contracts::installs::Source;
use evy_contracts::runtime_names::{Feature, Features};
use evy_host::api::{Draft, ModelState, ModelStatus, StartRequest};
use evy_host::deps::provider::Resolved;
use evy_host::log::LogSink;
use evy_host::runtime::native_tools;
use evy_host::runtime::pi::PiAdapter;
use evy_test_support::processes::kill;

use super::start::Window;
use super::waiting::message;
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PerHostSettings {
    a: HostTuning,
    b: HostTuning,
    /// More start failures than either host retries.
    failing_starts: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostTuning {
    title_chars: usize,
    restart_attempts: u32,
    #[serde(rename = "restart_delay_ms", deserialize_with = "millis")]
    restart_delay: Duration,
    restart_multiplier: u32,
}

impl HostTuning {
    fn settings(&self) -> evy_host::config::Settings {
        evy_host::config::Settings::defaults_with(|o| {
            o.limits.engine.title_chars = self.title_chars;
            o.timing.engine.restart_delay = self.restart_delay;
            o.timing.engine.restart_multiplier = self.restart_multiplier;
            o.timing.engine.restart_attempts = self.restart_attempts;
        })
        .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_crash_mid_turn_fails_the_turn_and_restarts_the_runtime() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host.plant().await;
    let old_pid = fakes.pi.agent_pid().unwrap();

    let crashed = host.prompt(Some(&conv), &FAKE.keywords.crash).await;
    assert!(
        crashed.turn_id.is_none() && !crashed.cancelled,
        "{crashed:?}"
    );
    assert_eq!(host.turn_ids(&conv).len(), 1);

    // Default backoff: the first restart comes after 1 s.
    let snap = host
        .wait_snap("restarted", |s| {
            s.runtime.state == RuntimeState::Ready
                && s.blocked.is_none()
                && s.runtime.restart_count == 1
        })
        .await;
    assert_eq!(fakes.pi.starts(), 2);
    assert_ne!(fakes.pi.agent_pid(), Some(old_pid));
    assert!(snap.runtime.agent.is_some());

    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert_eq!(
        fakes.pi.imports().len(),
        1,
        "the crashed turn left the row dirty"
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_restarts_back_off_then_fail_and_restart_runtime_recovers() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;

    fakes.pi.fail_next_starts(backoff.attempts);
    let crashed = host.prompt(None, &FAKE.keywords.crash).await;
    assert!(crashed.turn_id.is_none());
    let snap = host
        .wait_snap("failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    assert_eq!(snap.runtime.restart_count as usize, backoff.attempts);
    assert_eq!(fakes.pi.starts(), backoff.attempts + 1);
    let next = message(&new_id(), &FX.prompts.probe);
    let blocked = host.held(&next).await;
    assert!(matches!(blocked, Blocked::Failed { .. }), "{blocked:?}");

    host.send(Command::RestartRuntime);
    host.echoes_next(&next).await;
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.restart_count, 0);
    assert_eq!(fakes.pi.starts(), backoff.attempts + 2);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Kills the Pi that runs, and waits until EVY has done what follows.
async fn pi_stops(fixture: &HostFixture, host: &mut Host) -> HostSnapshot {
    let count = host.snap().runtime.restart_count;
    kill(fixture.fakes.pi.agent_pid().unwrap());
    host.wait_snap("the end of Pi dealt with", |s| match &s.runtime.state {
        RuntimeState::Failed { .. } => true,
        RuntimeState::Ready => s.runtime.restart_count > count && s.blocked.is_none(),
        _ => false,
    })
    .await
}

/// Each start works, and passes its check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_starts_then_stops_every_time_ends_failed() {
    let fixture = HostFixture::new();
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    for _ in 0..backoff.attempts {
        let snap = pi_stops(&fixture, &mut host).await;
        assert_eq!(snap.runtime.state, RuntimeState::Ready);
    }
    let snap = pi_stops(&fixture, &mut host).await;
    let RuntimeState::Failed { error } = &snap.runtime.state else {
        panic!("{:?}", snap.runtime)
    };
    assert!(error.contains("keeps stopping"), "{error}");
    assert_eq!(fixture.fakes.pi.starts(), backoff.attempts + 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_stayed_up_starts_the_count_again() {
    let fixture = HostFixture::new();
    let mut opts = Opts::default();
    opts.hooks.restart_backoff = Some(vec![FX.restart_backoff.delay]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    assert_eq!(
        pi_stops(&fixture, &mut host).await.runtime.state,
        RuntimeState::Ready
    );
    let settings = evy_host::config::Settings::defaults();
    host.clock.advance(settings.engine().restart_settled);
    assert_eq!(
        pi_stops(&fixture, &mut host).await.runtime.state,
        RuntimeState::Ready
    );
    let state = pi_stops(&fixture, &mut host).await.runtime.state;
    assert!(matches!(state, RuntimeState::Failed { .. }), "{state:?}");
    host.shutdown().await;
    fixture.assert_intact();
}

/// How often the engine had `fake` rebuilt, prepared and started.
fn runs(fake: &FakeAdapter) -> [usize; 3] {
    [fake.condemns(), fake.prepares(), fake.starts()]
}

/// Whether the runtime failed for good: Pi's agent did not fit because it `did`, before and after
/// EVY reinstalled Pi.
fn unfit(snap: &HostSnapshot, did: &str) -> bool {
    let says = format!("{did}. EVY reinstalled Pi and it still does not fit.");
    matches!(&snap.runtime.state, RuntimeState::Failed { error } if *error == says)
}

/// What an agent of the fake Pi that speaks another protocol did.
fn other_protocol() -> String {
    let agent = FakeAdapter::new(RuntimeKind::Pi, "", "").agent_name();
    let needs = ACP.protocol_version;
    let speaks = needs + 1;
    format!("{agent} speaks ACP protocol version {speaks}, EVY needs {needs}")
}

/// An unfit agent is reinstalled once, at every kind of start. Starting or building the same
/// install again would not help, so nothing is rebuilt after that until the agent has run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_that_does_not_fit_is_reinstalled_once_then_fails() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let failed = |s: &HostSnapshot| unfit(s, &other_protocol());
    let backoff = &FX.restart_backoff;

    pi.speak_other_protocol_on_next_starts(1);
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    assert_eq!(runs(pi), [1, 2, 2]);

    // After a crash: one supervised restart, one reinstall, no further attempt.
    pi.speak_other_protocol_on_next_starts(4);
    host.prompt(None, &FAKE.keywords.crash).await;
    let snap = host.wait_snap("failed after a crash", failed).await;
    assert_eq!(snap.runtime.restart_count, 1);
    assert_eq!(runs(pi), [2, 3, 4]);

    // The owner's restart and a new host each start it once, and rebuild nothing.
    host.send(Command::RestartRuntime);
    wait_until("the restart", || runs(pi) == [2, 4, 5]).await;
    host.wait_snap("failed after a restart", failed).await;
    host.shutdown().await;
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    host.wait_snap("failed in a new host", failed).await;
    assert_eq!(runs(pi), [2, 5, 6]);

    // Once it ran, it can be reinstalled again.
    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;
    host.prompt(None, &FX.prompts.greeting).await.ok();
    pi.speak_other_protocol_on_next_starts(1);
    host.send(Command::RestartRuntime);
    wait_until("the reinstall", || runs(pi) == [3, 8, 9]).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// EVY saves that it reinstalls, and forgets it once the runtime runs. Without the record it would
/// reinstall again and again, or never.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reinstall_that_cannot_be_saved_stops_evy() {
    for write in [Write::Insert, Write::Delete] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        let db = store_file(&fixture, StartPart::ChatStore);
        let _fault = WriteFault::on(&db, "settings", &[write]);
        fixture.fakes.pi.speak_other_protocol_on_next_starts(1);
        host.send(Command::RestartRuntime);
        let failure = host.failure().await;
        assert_eq!(failure.part, StartPart::ChatStore, "{write:?}: {failure}");
        assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    }
}

/// A pi-acp from before `session/load`, and what EVY says of it.
const OLD: &str = "0.0.8";
const TOO_OLD: &str = "Pi's ACP adapter at /evy/bin/pi-acp is version 0.0.8, and EVY needs 0.0.9 or \
     later";

/// It never starts: its version is known before that. What an install brings may be too old as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evys_own_copy_that_is_too_old_is_installed_again_once() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.run_version(OLD);
    let mut host = fixture.ready().await;
    assert_eq!(runs(pi), [1, 2, 1]);

    pi.run_version(OLD);
    pi.release(OLD);
    host.send(Command::RestartRuntime);
    host.wait_snap("too old again", |s| unfit(s, TOO_OLD)).await;
    assert_eq!(runs(pi), [2, 4, 1]);
    assert!(!host.snap().has(RuntimeKind::Pi, Feature::SessionLoad));
    host.shutdown().await;
    fixture.assert_intact();
}

/// Its version is known before the running runtime is stopped for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_to_a_copy_that_is_too_old_installs_it_again_once() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let mut host = fixture.ready_on(RuntimeKind::Hermes).await;

    pi.run_version(OLD);
    pi.release(OLD);
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    let failed = |s: &HostSnapshot| s.switch.as_ref().is_some_and(|w| w.error.is_some());
    let snap = host.wait_snap("the switch failed", failed).await;
    let error = snap.switch.unwrap().error.unwrap();
    assert!(error.contains(TOO_OLD), "{error}");
    assert!(error.ends_with("it still does not fit."), "{error}");
    assert_eq!(runs(pi), [1, 2, 0]);
    assert_eq!(runs(hermes), [0, 1, 1], "Hermes ran on");

    pi.run_version("0.0.7");
    pi.release("0.0.36");
    host.switch(RuntimeKind::Pi).await;
    assert_eq!(runs(pi), [2, 4, 1]);
    host.shutdown().await;
    fixture.assert_intact();
}

/// `<data>/runtimes/installs/` held pinned copies of the runtimes, some folders of them read-only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_pinned_installs_are_removed_once_the_programs_pass() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = HostFixture::new();
    let installs = fixture.dir.join("runtimes/installs");
    let bin = installs.join("pi-0123456789abcdef/node/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("node"), "").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o500)).unwrap();
    let beside = fixture.dir.join("runtimes/pi/home/kept");
    std::fs::create_dir_all(&beside).unwrap();

    fixture.fakes.pi.fail_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let failed = |s: &HostSnapshot| matches!(s.runtime.state, RuntimeState::Failed { .. });
    host.wait_snap("failed to prepare", failed).await;
    assert!(bin.join("node").is_file(), "the programs have not passed");

    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;
    assert!(!installs.exists());
    assert!(beside.is_dir());
    host.shutdown().await;
    fixture.assert_intact();
}

/// What each runtime can do is known once it was prepared.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_snapshot_has_the_features_of_each_version_found() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    pi.run_version("0.0.10");
    hermes.run_version("1.0.7");
    let mut host = fixture.ready().await;
    let shown = |s: &HostSnapshot, kind| {
        let features = s.features.get(&kind).into_iter();
        features.flat_map(Features::iter).collect::<Vec<_>>()
    };
    let snap = host.snap();
    assert_eq!(shown(&snap, RuntimeKind::Pi), [Feature::SessionLoad]);
    assert_eq!(shown(&snap, RuntimeKind::Hermes), []);
    let described = snap.runtime.description.unwrap().features;
    assert_eq!(described, snap.features[&RuntimeKind::Pi]);

    hermes.run_version("1.0.8");
    host.switch(RuntimeKind::Hermes).await;
    let features = [Feature::SessionClose, Feature::SessionLoad];
    assert_eq!(shown(&host.snap(), RuntimeKind::Hermes), features);
    host.shutdown().await;
    fixture.assert_intact();
}

/// A reinstall that failed is tried again by the next supervised restart, which prepares.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reinstall_that_failed_is_tried_again() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;

    pi.speak_other_protocol_on_next_starts(1);
    pi.fail_next_prepare();
    host.prompt(None, &FAKE.keywords.crash).await;
    host.wait_snap("restarted twice", |s| {
        s.runtime.state == RuntimeState::Ready
            && s.blocked.is_none()
            && s.runtime.restart_count == 2
    })
    .await;
    assert_eq!(runs(pi), [1, 3, 3]);
    host.shutdown().await;
}

/// Any supervised launch that failed before it was prepared prepares again: here one that could not
/// mark the install, so no reinstall is saved, then one that only prepared.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_supervised_restart_prepares_until_preparing_succeeds() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(backoff.delay);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;

    pi.speak_other_protocol_on_next_starts(1);
    pi.fail_next_condemn();
    pi.fail_next_prepare();
    host.prompt(None, &FAKE.keywords.crash).await;
    host.wait_snap("restarted three times", |s| {
        s.runtime.state == RuntimeState::Ready
            && s.blocked.is_none()
            && s.runtime.restart_count == 3
    })
    .await;
    assert_eq!(runs(pi), [1, 3, 3]);
    host.shutdown().await;
}

/// The owner replaced a program while the runtime ran: its features and dependencies are of the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_supervised_restart_prepares_again_when_a_program_changed() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
    pi.change_program();
    host.prompt(None, &FAKE.keywords.crash).await;
    host.wait_snap("restarted once", |s| {
        s.runtime.state == RuntimeState::Ready
            && s.blocked.is_none()
            && s.runtime.restart_count == 1
    })
    .await;
    assert_eq!(runs(pi), [0, 2, 3]);
    host.shutdown().await;
}

/// The saved reinstall is of one version: I may have updated the agent since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_version_allows_another_reinstall() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.speak_other_protocol_on_next_starts(3);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_snap("failed", |s| unfit(s, &other_protocol()))
        .await;
    assert_eq!(runs(pi), [1, 2, 2]);

    pi.run_version("0.0.99");
    host.send(Command::RestartRuntime);
    wait_until("the reinstall", || runs(pi) == [2, 4, 4]).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// pi-acp in the owner's home, as one look at this computer reports it.
fn pi_acp(source: Source) -> Resolved {
    Resolved {
        tool: "pi-acp".to_owned(),
        program: "/home/.local/bin/pi-acp".into(),
        version: Some("0.0.36".to_owned()),
        source,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_the_owner_installed_is_never_reinstalled() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.run_from(pi_acp(Source::Found));
    pi.speak_other_protocol_on_next_starts(1);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let failed = |s: &HostSnapshot, why: &str| {
        let says = format!("{why}. EVY did not install /home/.local/bin/pi-acp");
        matches!(&s.runtime.state, RuntimeState::Failed { error } if error.contains(&says))
    };
    host.wait_snap("failed", |s| failed(s, &other_protocol()))
        .await;
    assert_eq!(runs(pi), [0, 1, 1]);

    pi.run_version(OLD);
    host.send(Command::RestartRuntime);
    let why = TOO_OLD.replace("/evy/bin", "/home/.local/bin");
    host.wait_snap("too old", |s| failed(s, &why)).await;
    assert_eq!(runs(pi), [0, 2, 1]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_evy_installed_is_saved_and_reinstalled_once_and_the_owners_in_its_place_never() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.run_from(pi_acp(Source::InstalledByEvy));
    // What a failed preparation installed is saved too.
    pi.fail_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let installed = pi_acp(Source::InstalledByEvy);
    let saved = |host: &Host| host.store.installed_program("pi-acp").unwrap();
    host.wait_snap("failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert_eq!(saved(&host).as_ref(), Some(&installed));
    host.shutdown().await;

    pi.speak_other_protocol_on_next_starts(1);
    let before = runs(pi);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(saved(&host), Some(installed));
    assert_eq!(runs(pi), [before[0] + 1, before[1] + 2, before[2] + 2]);
    host.shutdown().await;

    // The same path and version, and a look that knows it is another file.
    pi.run_from(pi_acp(Source::Found));
    pi.speak_other_protocol_on_next_starts(1);
    let before = runs(pi);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.wait_snap("failed", |s| {
        matches!(&s.runtime.state, RuntimeState::Failed { error }
            if error.contains("EVY did not install /home/.local/bin/pi-acp"))
    })
    .await;
    assert_eq!(runs(pi)[0], before[0], "nothing was condemned");
    host.shutdown().await;
    fixture.assert_intact();
}

/// The target of a switch is reinstalled once too; then the switch goes back. The next switch to it
/// starts it without a rebuild.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_to_a_runtime_that_does_not_fit_reinstalls_it_once_then_goes_back() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let mut host = fixture.ready_on(RuntimeKind::Hermes).await;

    pi.speak_other_protocol_on_next_starts(2);
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    let snap = host
        .wait_snap("back on Hermes", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
                && s.runtime.kind == RuntimeKind::Hermes
                && s.runtime.state == RuntimeState::Ready
                && s.blocked.is_none()
        })
        .await;
    let error = snap.switch.unwrap().error.unwrap();
    assert!(error.ends_with("it still does not fit."), "{error}");
    assert_eq!(runs(pi), [1, 2, 2]);
    assert_eq!(runs(hermes), [0, 1, 2]);

    host.switch(RuntimeKind::Pi).await;
    assert_eq!(runs(pi), [1, 3, 3]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_runtime_replaces_the_connection() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host.plant().await;
    let old_pid = fakes.pi.agent_pid().unwrap();

    host.send(Command::RestartRuntime);
    wait_until("new agent", || fakes.pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.pi.prepares(), 2);
    assert_ne!(fakes.pi.agent_pid(), Some(old_pid));
    // A planned restart is not a supervised one.
    assert_eq!(host.snap().runtime.restart_count, 0);
    // The row is clean but the new connection has not loaded it: load, no import.
    assert_eq!(
        host.prompt(Some(&conv), &FX.recall.code.ask).await.ok(),
        FX.recall.code.answer
    );
    assert!(fakes.pi.imports().is_empty());
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planned_stop_during_a_switch_is_not_supervised() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let backoff = &FX.restart_backoff;
    let opts = backoff.opts(backoff.planned_stop_delay);
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let pi_pid = fakes.pi.agent_pid().unwrap();

    host.switch(RuntimeKind::Hermes).await;
    assert_exits(pi_pid, TIMING.timeout(), "the switch").await;
    // Many times the restart delay: a supervised restart would have happened by now.
    waits::never("a supervised restart", || fakes.pi.starts() != 1).await;
    let snap = host.snap();
    assert_eq!(snap.runtime.restart_count, 0);
    assert_eq!(
        (snap.runtime.kind, snap.runtime.state),
        (RuntimeKind::Hermes, RuntimeState::Ready)
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_cancels_the_turn_stops_the_runtime_and_releases_the_lock() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();
    assert!(DataLayout::new(&fixture.dir).lock().is_err());

    let conv = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    // Losing every sender once `Shutdown` is in is not host death: the stop stays graceful
    // (the adapter is stopped, which an abrupt stop never does).
    host.send(Command::Shutdown);
    host.commands = None;
    host.wait_done().await;
    assert!(host.seen.iter().any(|e| matches!(
        e,
        Event::TurnFailed { conversation_id, cancelled: true, .. } if *conversation_id == conv
    )));
    assert_eq!(host.store.counts().unwrap().records, 0);
    assert_eq!(fakes.pi.stops(), 1);
    assert!(!alive(pid), "the agent was stopped");
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    lock_released(&fixture.dir, "lock released").await;
    drop(host);

    let mut host = fixture.ready().await;
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

/// A restart while a session is still being set up stops the old agent at once: the stop does
/// not wait for the session task that still holds the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_during_session_setup_stops_the_old_agent() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    // The held agent does not read its closed input, so the stop ends with the grace.
    let opts = Opts::tuned(|o| {
        o.timing.engine.stop_grace = TIMING.settle();
    });
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let old_pid = fakes.pi.agent_pid().unwrap();
    fakes.pi.hold_sessions().unwrap();
    host.begin(None, &FX.prompts.greeting).await;

    host.send(Command::RestartRuntime);
    assert_exits(old_pid, TIMING.timeout(), "the restart").await;
    fakes.pi.release_sessions().unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// `evy --data-dir target/dev-hosts/a` passes a relative path; runtime launches and hook files
/// need absolute ones, so the engine resolves it before the adapters (and the snapshot) see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relative_data_dir_is_made_absolute() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let fakes = Fakes::new(tmp.path());
    let absolute = tmp.path().join(&FX.layout.host);
    let cwd = std::env::current_dir().unwrap();
    let common = cwd
        .ancestors()
        .find(|a| absolute.starts_with(a))
        .expect("a common ancestor");
    let ups = cwd.strip_prefix(common).unwrap().components().count();
    let relative = (0..ups)
        .fold(PathBuf::new(), |p, _| p.join(".."))
        .join(absolute.strip_prefix(common).unwrap());
    assert!(relative.is_relative());

    let mut host = Host::ready(&relative, &fakes, Opts::default()).await;
    let snap = host.snap();
    assert!(snap.data_dir.is_absolute(), "{}", snap.data_dir.display());
    assert_eq!(
        snap.data_dir.canonicalize().unwrap(),
        absolute.canonicalize().unwrap()
    );
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    assert_intact(&absolute);
}

/// The saved runtime is the one the next start uses. Any value EVY does not write fails the start,
/// until I pick one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_agent_choice_asks_me_to_pick() {
    let fixture = HostFixture::new();
    let default = evy_host::config::Settings::defaults()
        .host()
        .default_runtime();
    let picked = default.other();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
    assert_eq!(host.saved_runtime(), Some(default));
    assert_eq!(host.snap().selected_runtime, default);
    host.shutdown().await;
    drop(host);

    let word = picked.as_str();
    for wrong in [
        String::new(),
        format!("{word}x"),
        format!(" {word}"),
        word.to_uppercase(),
    ] {
        save_agent_choice(&fixture, &wrong);
        let refused = Host::try_start(&fixture.dir, &fixture.fakes, Opts::default()).err();
        let refused = refused.unwrap_or_else(|| panic!("started on {wrong:?}"));
        assert_eq!(refused.part, StartPart::AgentChoice, "{refused}");
        assert_eq!(refused.cause, Some(StartCause::UnknownAgent(wrong)));
    }

    let mut window = Window::offline(&fixture.dir, &fixture.fakes);
    window.ask(StartRequest::Start);
    assert_eq!(window.failure().await.part, StartPart::AgentChoice);
    window.ask(StartRequest::ChooseAgent(picked));
    let mut host = window.host_on(picked).await;
    assert_eq!(host.saved_runtime(), Some(picked));
    host.shutdown().await;
    drop((host, window));
    lock_released(&fixture.dir, "the starter's lock").await;

    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host.wait_ready(picked).await;
    assert_eq!(snap.selected_runtime, picked);
    host.shutdown().await;
}

/// Writes `word` as the saved runtime of a host that does not run.
fn save_agent_choice(fixture: &HostFixture, word: &str) {
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).db()).unwrap();
    db.execute(
        "UPDATE settings SET value = ?2 WHERE key = ?1",
        [settings_keys::selected_runtime(), word],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_choice_given_at_launch_replaces_an_invalid_one() {
    let fixture = HostFixture::new();
    fixture.ready().await.shutdown().await;
    save_agent_choice(&fixture, "pie");
    let given = || Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..Opts::default()
    };
    // One that cannot be saved is no choice.
    let db = store_file(&fixture, StartPart::ChatStore);
    let fault = WriteFault::on_selected_runtime(&db, &[Write::Insert]);
    let refused = Host::try_start(&fixture.dir, &fixture.fakes, given()).err();
    assert_eq!(refused.expect("EVY started").part, StartPart::ChatStore);
    drop(fault);

    let mut host = Host::start(&fixture.dir, &fixture.fakes, given());
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(host.saved_runtime(), Some(RuntimeKind::Hermes));
    host.shutdown().await;
}

/// What was given at launch does not undo a switch I made since, when EVY starts again behind the same
/// window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_choice_given_at_launch_is_for_the_first_start() {
    let fixture = HostFixture::new();
    let dir = fixture.dir.clone();
    let mut window = Window::with_config(&fixture.fakes, move || {
        let mut config = HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir));
        config.runtime = Some(RuntimeKind::Pi);
        Ok(config)
    });
    window.ask(StartRequest::Start);
    let mut host = window.host_on(RuntimeKind::Pi).await;
    host.switch(RuntimeKind::Hermes).await;
    // EVY stops by itself, as before every second start: the window is told once it can ask for one.
    let unwritable = (DataLayout::new(&fixture.dir).local_file()).with_extension("json.tmp");
    std::fs::create_dir(&unwritable).unwrap();
    window.ask(StartRequest::SaveDraft(Draft {
        conversation: None,
        id: None,
        text: FX.prompts.greeting.clone(),
    }));
    host.wait_done().await;
    drop(host);
    assert_eq!(window.failure().await.part, StartPart::DataFolder);
    std::fs::remove_dir(&unwritable).unwrap();
    window.ask(StartRequest::Start);
    let mut host = window.host_on(RuntimeKind::Hermes).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_served_context_logs_a_warning_for_either_runtime() {
    struct ShortContext(watch::Sender<ModelStatus>);
    #[async_trait]
    impl ModelManager for ShortContext {
        fn start(&self, _log: LogSink) {}
        fn report_to(&self, _failures: mpsc::UnboundedSender<StartFailure>) {}
        fn status(&self) -> watch::Receiver<ModelStatus> {
            self.0.subscribe()
        }
        async fn shutdown(&self) {}
        async fn pause(&self, _step: String) {}
        fn show_update(&self, _step: String) {}
        async fn end_servers(&self, _program: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn resume(&self) {}
    }

    let tokens = FX.short_context_tokens;
    for kind in RuntimeKind::ALL {
        let model = ShortContext(watch::Sender::new(ModelStatus {
            state: ModelState::Ready,
            context_length: Some(tokens),
            ..ModelStatus::default()
        }));
        let fixture = HostFixture::new();
        let opts = Opts {
            runtime: Some(kind),
            model: Arc::new(model),
            ..Opts::default()
        };
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        host.wait_logged(&format!(
            "{tokens}-token context but {} expects",
            kind.display_name()
        ))
        .await;
        assert_eq!(host.snap().model.context_length, Some(tokens));
        assert_eq!(
            host.saved_runtime(),
            Some(kind),
            "the --runtime override is saved"
        );
        host.shutdown().await;
    }
}

/// The manager writes to the chat store beside the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_that_fails_the_model_manager_stops_evy() {
    let fixture = HostFixture::new();
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let met = StartFailure::at(StartPart::ChatStore, &db, &anyhow::anyhow!("disk full"));
    model.meet(met.clone());
    assert_eq!(host.failure().await, met);
}

/// The model is not started for a runtime that refuses its settings, only for the one the owner
/// then switches to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_starts_with_the_first_runtime_that_accepts_its_settings() {
    let fixture = HostFixture::new();
    fixture.fakes.hermes.refuse_settings();
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        runtime: Some(RuntimeKind::Hermes),
        model: model.clone(),
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    host.wait_snap("the start failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert_eq!(model.starts(), 0);

    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(model.starts(), 1);
    host.send(Command::RestartRuntime);
    host.wait_snap("the restart began", |s| {
        s.runtime.state != RuntimeState::Ready
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(model.starts(), 1);
    host.shutdown().await;
}

/// Two engines in one process, each on its own deliberately small settings: titles and retries
/// follow each host's snapshot and never the other's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_engines_keep_their_own_operational_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let tuning = &FX.per_host_settings;
    let [name_a, name_b] = &FX.layout.pair_fakes;
    let fakes_a = Fakes::new(&tmp.path().join(name_a));
    let fakes_b = Fakes::new(&tmp.path().join(name_b));
    let opts = |name, settings| Opts {
        name,
        settings: Some(settings),
        ..Opts::default()
    };
    let (dir_a, dir_b) = (
        tmp.path().join(name_a).join(&FX.layout.host),
        tmp.path().join(name_b).join(&FX.layout.host),
    );
    let (mut a, mut b) = tokio::join!(
        Host::ready(&dir_a, &fakes_a, opts(&FX.hosts.a, tuning.a.settings())),
        Host::ready(&dir_b, &fakes_b, opts(&FX.hosts.b, tuning.b.settings())),
    );

    let prompt = FX.prompts.story.as_str();
    let (_, _) = tokio::join!(a.prompt(None, prompt), b.prompt(None, prompt));
    let title = |host: &Host| {
        host.seen
            .iter()
            .find_map(|e| match e {
                Event::TurnStarted { title, .. } => Some(title.clone()),
                _ => None,
            })
            .expect("a started turn")
    };
    let short = tuning.a.title_chars;
    assert_eq!(
        title(&a),
        evy_contracts::record::title_from_prompt(prompt, short)
    );
    assert!(title(&a).chars().count() <= short);
    assert_eq!(title(&b), prompt);

    fakes_a.pi.fail_next_starts(tuning.failing_starts);
    fakes_b.pi.fail_next_starts(tuning.failing_starts);
    let crash = FAKE.keywords.crash.as_str();
    let (_, _) = tokio::join!(a.prompt(None, crash), b.prompt(None, crash));
    let failed = |s: &HostSnapshot| matches!(s.runtime.state, RuntimeState::Failed { .. });
    let (snap_a, snap_b) = tokio::join!(
        a.wait_snap("A failed", failed),
        b.wait_snap("B failed", failed)
    );
    assert_eq!(
        snap_a.runtime.restart_count as usize,
        tuning.a.restart_attempts as usize
    );
    assert_eq!(
        snap_b.runtime.restart_count as usize,
        tuning.b.restart_attempts as usize
    );
    assert_eq!(fakes_a.pi.starts(), tuning.a.restart_attempts as usize + 1);
    assert_eq!(fakes_b.pi.starts(), tuning.b.restart_attempts as usize + 1);

    tokio::join!(a.shutdown(), b.shutdown());
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

/// A process that closed every inherited descriptor (as Python's `subprocess` does) still carries
/// the mark's variable, where the system shows it: the cleanup at startup ends it by that alone,
/// and leaves the same program without the variable running.
#[tokio::test]
async fn the_variable_alone_marks_a_process() {
    let tmp = tempfile::tempdir().unwrap();
    let config = HostConfig::new("marks", tmp.path(), idle_target(tmp.path()));
    let place = native_tools::command_marks(&config.layout(), RuntimeKind::Pi);
    let value = "a launch's mark";
    std::fs::create_dir_all(place.path.parent().unwrap()).unwrap();
    std::fs::write(&place.path, value).unwrap();
    // The fake agent waits for its first request. macOS shows its environment, unlike that of the
    // system's own programs.
    let start = |name: &str, mark: Option<&str>| {
        let mut command = tokio::process::Command::new(AGENT);
        command
            .arg("--state-dir")
            .arg(tmp.path().join(name))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(value) = mark {
            command.env(&place.variable, value);
        }
        command.spawn().unwrap()
    };
    let mut marked = start("marked", Some(value));
    let mut alike = start("alike", None);

    let pi = PiAdapter::new(&config);
    pi.cleanup(LogSink::discard()).await.unwrap();

    let ended = timeout(TIMING.timeout(), marked.wait()).await;
    assert!(!ended.expect("the marked process ends").unwrap().success());
    assert!(alike.try_wait().unwrap().is_none(), "the unmarked one runs");
    assert!(!place.path.exists());
}
