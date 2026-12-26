//! What a computer without Pi, Hermes, the browser server and the step checker's library gets: each
//! official installer runs for real, at the latest release, and EVY runs on what it left. "Computer"
//! is the folder every live test shares (`home_dir` in `config/fixtures/host/live.json`), never the
//! real home. It may hold the programs already: delete it to see them installed. Run with
//! `scripts/check.sh --only live-install`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::path::Path;
use std::sync::LazyLock;
use std::time::Instant;

use evy_contracts::runtime_names::{Feature, RuntimeKind};
use evy_contracts::version;
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::deps::environment::HostEnvironment;
use evy_host::deps::manager::{ToolManager, WantedUpdate};
use evy_host::deps::progress::ProgressSink;
use evy_host::deps::provider::UpdateProgress;
use evy_host::deps::{Purpose, registry};
use evy_host::log::LogSink;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_host::runtime::{RuntimeAdapter, RuntimeDescription};
use serde_json::Value;

#[expect(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use support::live::{ADAPTERS, Dir, HookRoute, LIVE, fixture, host_config, on_installed_programs};
use support::scripted_model::{ModelFixture, Remembers};

/// The tool of `config/dependencies.json` that both runtimes start for the browser.
const BROWSER_SERVER: &str = "chrome-devtools-mcp";

/// How the status line starts while EVY installs something: `installing` in
/// `config/install/messages.json`, up to the tool's name.
static INSTALLING: LazyLock<String> = LazyLock::new(|| {
    let messages: Value = fixture(
        "messages.json",
        include_str!("../../../config/install/messages.json"),
    );
    let (start, _) = (messages["installing"].as_str().unwrap())
        .split_once("{tool}")
        .unwrap();
    start.to_owned()
});

/// A developer may have them set.
#[test]
fn a_live_test_uses_no_program_the_environment_names() {
    let with = |named: bool| {
        let programs = LIVE.named_programs.iter().filter(|_| named);
        let environment = programs.fold(Environment::empty(), |rest, name| {
            rest.with(name, "/elsewhere/program")
        });
        Settings::resolve(&on_installed_programs(environment)).unwrap()
    };
    assert_eq!(with(true), with(false));
}

fn adapter(kind: RuntimeKind, config: &HostConfig) -> Box<dyn RuntimeAdapter> {
    match kind {
        RuntimeKind::Pi => Box::new(PiAdapter::new(config)),
        RuntimeKind::Hermes => Box::new(HermesAdapter::new(config)),
    }
}

/// Prepares `runtime` and returns what the status line said meanwhile. Between two steps it was never
/// silent for as long as EVY takes for a broken agent.
async fn prepare(runtime: &dyn RuntimeAdapter) -> Vec<String> {
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    let progress = ProgressSink::new(move |step| tell.send((Instant::now(), step)).unwrap());
    let began = Instant::now();
    let prepared = runtime.prepare(&progress).await;
    let ended = Instant::now();
    let told: Vec<(Instant, String)> = std::iter::from_fn(|| told.try_recv().ok()).collect();
    let kind = runtime.kind();
    prepared.unwrap_or_else(|e| panic!("preparing {kind}: {e:#}\nafter {told:#?}"));

    let silent = Settings::defaults().engine().fixes.silent_timeout;
    let begins = std::iter::once(began).chain(told.iter().map(|(at, _)| *at));
    let ends = told.iter().map(|(at, _)| *at).chain([ended]);
    let steps = std::iter::once("its beginning").chain(told.iter().map(|(_, step)| step.as_str()));
    for ((begin, end), step) in begins.zip(ends).zip(steps) {
        let took = end - begin;
        eprintln!("{kind}: {took:?} after {step:?}");
        assert!(
            took < silent,
            "{kind} was silent for {took:?} after {step:?}"
        );
    }
    told.into_iter().map(|(_, step)| step).collect()
}

/// The versions found are known, and a latest release has everything the table gives a version.
fn assert_described(described: &RuntimeDescription) {
    let kind = described.kind;
    eprintln!("{kind}: {:?}, {:?}", described.versions, described.features);
    assert!(
        described.versions.contains_key(kind.features_program()),
        "{described:#?}"
    );
    for feature in Feature::ALL {
        assert_eq!(
            described.features.has(feature),
            kind.first_with(feature).is_some(),
            "{feature:?}: {described:#?}"
        );
    }
}

/// The browser server is there with its version, and no program is from outside `computer`.
fn assert_programs(runtime: &dyn RuntimeAdapter, computer: &Path) {
    let programs = runtime.programs();
    let server = programs.iter().find(|found| found.tool == BROWSER_SERVER);
    assert!(
        server.is_some_and(|found| found.version.is_some()),
        "{programs:#?}"
    );
    for found in &programs {
        assert!(found.program.starts_with(computer), "{found:#?}");
    }
}

/// The library of the step checker, which no runtime installs, comes from its official source into this
/// host's own folder.
async fn install_the_checkers_library(manager: &ToolManager) {
    let library = registry().unwrap().chosen(Purpose::StepChecker).unwrap();
    let (progress, mut steps) = ProgressSink::channel();
    let changed = manager.install(library, &progress).await;
    changed.result.unwrap();
    assert!(steps.try_recv().is_ok(), "{library} was there already");
}

/// Every tool of the host but the model server is at the latest version its makers publish, and an
/// update to that version changes nothing.
async fn assert_an_update_changes_nothing(config: &HostConfig) {
    let owner = HostEnvironment::from_process();
    let manager = ToolManager::for_host(registry().unwrap(), config, &owner, None).unwrap();
    install_the_checkers_library(&manager).await;
    let found = manager.look().await.unwrap();
    assert!(!found.is_empty());
    let newest = manager.newest().await;
    assert_eq!(found.len(), newest.len());
    for (found, latest) in found.into_iter().zip(newest) {
        let tool = found.tool;
        let latest = latest.unwrap();
        let current = found
            .program
            .unwrap_or_else(|| panic!("{tool} is not there"));
        let version = current.version.clone().unwrap();
        assert!(
            version::at_least(&version, &latest).unwrap(),
            "{tool} is {version}, and {latest} is out: delete {} to install it again",
            config.install_home.as_ref().unwrap().display()
        );
        let (updating, mut steps) = ProgressSink::channel();
        let progress = UpdateProgress {
            updating,
            going_back: ProgressSink::discard(),
        };
        let wanted = WantedUpdate {
            current: current.clone(),
            latest,
        };
        let changed = manager.update(&wanted, &progress).await;
        changed.result.unwrap();
        assert_eq!(steps.try_recv().ok(), None, "{tool}");
        assert_eq!(changed.now[0].program, Some(current));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs the official installers; CI job: EVY Live install"]
async fn the_official_installers_leave_both_runtimes_ready() {
    let (script, _hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    for kind in RuntimeKind::ALL {
        let dir = Dir::new();
        let guard = RuntimeGuard::new([&dir.path]);
        let config = host_config(&ADAPTERS.host_name, &dir.path, model.settings.clone(), kind);
        let route = HookRoute::start().await;
        let runtime = adapter(kind, &config);
        eprintln!("{kind}: {:#?}", prepare(&*runtime).await);
        assert_described(&runtime.describe());
        assert_programs(&*runtime, config.install_home.as_ref().unwrap());

        let begins = Instant::now();
        let started = (runtime
            .start(LogSink::stderr(), route.endpoint().into())
            .await)
            .unwrap_or_else(|e| panic!("starting {kind}: {e:#}"));
        let took = begins.elapsed();
        eprintln!("{kind}: started in {took:?}");
        // Every other live test waits so long for an agent that is installed.
        assert!(took < TIMING.live(), "{kind} started in {took:?}");
        assert_eq!(started.info.name, ADAPTERS.agents.of(kind));
        let sessions = started.conn.list_sessions().await;
        assert_eq!(
            sessions.unwrap(),
            Vec::<String>::new(),
            "a new host has no chat"
        );

        started.conn.shutdown(TIMING.short_timeout()).await;
        runtime.stop().await.unwrap();
        guard.assert_none_left().await;
        // The last runtime's install leaves the tools of both.
        if Some(&kind) == RuntimeKind::ALL.last() {
            assert_an_update_changes_nothing(&config).await;
        }
    }
}

/// The second time EVY starts, it finds what the first left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs the official installers; CI job: EVY Live install"]
async fn a_second_prepare_installs_nothing() {
    let (script, _hold) = Remembers::new();
    let model = ModelFixture::start(script).await;
    for kind in RuntimeKind::ALL {
        let dir = Dir::new();
        let config = host_config(&ADAPTERS.host_name, &dir.path, model.settings.clone(), kind);
        let first = adapter(kind, &config);
        prepare(&*first).await;

        let second = adapter(kind, &config);
        let steps = prepare(&*second).await;
        assert!(!steps.is_empty(), "{kind} reported nothing");
        let installs = steps.iter().find(|step| step.starts_with(&*INSTALLING));
        assert_eq!(installs, None, "{kind}: {steps:#?}");
        let programs = second.programs();
        assert!(!programs.is_empty(), "{kind} has no program");
        assert_eq!(programs, first.programs());
        assert_eq!(second.describe().versions, first.describe().versions);
    }
}
