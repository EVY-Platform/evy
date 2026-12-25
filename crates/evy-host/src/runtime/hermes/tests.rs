use std::cell::{Cell, RefCell};
use std::sync::LazyLock;

use evy_contracts::installs::Source;
use evy_contracts::runtime_names::{Feature, ToolGroup};
use serde_json::{Value, json};

use super::import::{import_spec, imported, message_uid};
use super::*;
use crate::acp::{Unfit, UnfitInstall};
use crate::disk::block_atomic_write;
use crate::process_group::group_alive;
use crate::runtime::browser::idle_target;
use crate::runtime::fake_home::{self, HOME};
use crate::runtime::process::ProcessRecord;
use crate::runtime::tests::{KillsGroup, started};
use evy_test_support::environment;
use evy_test_support::timing::TIMING;
use evy_test_support::waits;

impl HermesAdapter {
    fn launch_now(&self) -> LaunchGroups {
        self.native.now()
    }
}

/// `config/fixtures/host/hermes.json`. `{seen}` is filled in by the tests.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    host: HostFixture,
    config_path: String,
    /// What the profile folder holds after a launch: the config and the plugin folder.
    profile_files: Vec<String>,
    plugins_dir: String,
    workspace_dir: String,
    stale_config: String,
    /// Octal permission bits of the owner-only config.
    private_mode: String,
    import_spec: ImportSpecFixture,
    message_uids: MessageUids,
    staging: Staging,
    description: Description,
    prepare: Prepare,
    launch: LaunchCase,
    fake_bin: FakeBin,
    readiness: Readiness,
    not_ready: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFixture {
    name: String,
    data_dir: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportSpecFixture {
    session_id: String,
    empty_session_id: String,
    turns: Vec<HistoryTurn>,
    cwd: String,
    source: String,
    roles: Vec<String>,
    /// Float epoch seconds of the first messages.
    timestamps: Vec<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageUids {
    session_ids: [String; 2],
    turns: Vec<HistoryTurn>,
    hex_chars: usize,
}

/// Fake import scripts, run as Hermes' Python (`$1` is `-`, `$2` the import file).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Staging {
    turn: HistoryTurn,
    recalled: String,
    seen_file: String,
    ok_session_id: String,
    ok_script: String,
    fail_session_id: String,
    fail_script: String,
    fail_stderr: String,
    /// Replaces the staging file with a folder, which deleting a file cannot remove.
    kept_session_id: String,
    kept_script: String,
    slow_session_id: String,
    slow_script: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    workspace: String,
    command_tail: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    updated_version: String,
    /// A `pm install` that leaves nothing, and says `said`.
    failing_pm: String,
    said: String,
    failure: String,
}

/// The launch of the Hermes found. Paths are below the data folder.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchCase {
    host_env: BTreeMap<String, String>,
    /// The variable with the home of the computer Hermes is on.
    computer_home: String,
    absent: Vec<String>,
    home_variable: String,
    data: String,
    lock_variable: String,
    locks: String,
    fixed: BTreeMap<String, String>,
    gateway_args: Vec<String>,
    attach_args: Vec<String>,
    acp_args: Vec<String>,
}

/// A fake `hermes`: the gateway waits for SIGTERM (and exits 1, as Hermes does); anything
/// else is a readiness probe that never answers ACP and runs until it is stopped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FakeBin {
    gateway: String,
    probe: String,
    /// Answers `gateway attach`: prints `ticket`, and refuses unless the shell condition
    /// `{ready}` holds.
    attach: String,
    /// Holds once `acp` noted its start.
    acp_started: String,
    never: String,
    /// Answers every ACP request. Notes its start in the file `acps` of the workspace.
    acp: String,
    ticket: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Readiness {
    #[serde(rename = "poll_ms", deserialize_with = "crate::config::timing::millis")]
    poll: Duration,
    #[serde(
        rename = "startup_timeout_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    startup_timeout: Duration,
    #[serde(
        rename = "stop_timeout_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    stop_timeout: Duration,
    probe_error: String,
    never_ready: Vec<NeverReady>,
    ready_on: usize,
    /// The attempt after which the fake gateway has stopped, and why.
    stopped_on: usize,
    stopped_error: String,
}

/// The readiness loop with a probe that fails after running `probe_ms` every time.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NeverReady {
    #[serde(
        rename = "probe_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    probe: Duration,
    attempts: usize,
    /// When the loop gives up, after it started.
    #[serde(
        rename = "returned_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    returned: Duration,
    error: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/hermes.json"
    ))
    .unwrap()
});

fn config_in(root: &Path) -> HostConfig {
    let mut config = HostConfig::new(&FX.host.name, root, idle_target(root));
    config.install_home = Some(fake_home::home_of(root));
    config
}

fn adapter(root: &Path) -> HermesAdapter {
    HermesAdapter::new(&config_in(root))
}

fn fixture_root() -> &'static Path {
    Path::new(&FX.host.data_dir)
}

/// The fixture's environment of the host process.
fn owner() -> HostEnvironment {
    let vars = FX.launch.host_env.iter();
    let vars = vars.map(|(k, v)| (k.into(), v.into()));
    HostEnvironment::from_vars(vars.chain([("PATH".into(), environment::search_path())]))
}

fn hosted(root: &Path, settings: crate::config::Settings) -> HermesAdapter {
    HermesAdapter::for_owner(&config_in(root).with_settings(settings), owner())
}

/// Puts every program in the home of `a`, its dependencies in the data folder, and what Hermes does
/// beyond answering EVY's questions: `hermes`, and `python` as its Python.
fn seeded(a: &HermesAdapter, hermes: &str, python: &str) -> Programs {
    let home = a.programs.home();
    fake_home::put_browser_server(home);
    fake_home::put_hermes(home, &HOME.versions[HERMES], &HOME.hermes_commits, hermes);
    fake_home::put(home, &HOME.hermes_python, &format!("#!/bin/sh\n{python}"));
    let data = a.layout.hermes_data();
    std::fs::create_dir_all(&data).unwrap();
    let commits = std::process::Command::new("/bin/sh")
        .args(["-c", &HOME.hermes_commits])
        .env("HERMES_HOME", &data)
        .status();
    assert!(commits.unwrap().success());
    fake_home::programs(home)
}

/// What the `pm` of the Hermes that `a` found was called with.
fn pm_calls(a: &HermesAdapter) -> Vec<String> {
    match std::fs::read_to_string(a.layout.hermes_data().join(&HOME.hermes_calls)) {
        Ok(calls) => calls.lines().map(str::to_owned).collect(),
        Err(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
            Vec::new()
        }
    }
}

fn rendered(a: &HermesAdapter, tools: Option<&ToolEndpoint>) -> String {
    profiles::render_hermes(&a.model, tools, &a.launch_now(), &a.timing).unwrap()
}

#[test]
fn names_and_description() {
    let d = &FX.description;
    let a = adapter(fixture_root());
    let desc = a.describe();
    assert_eq!(desc.kind, RuntimeKind::Hermes);
    assert_eq!(
        Path::new(&desc.session_cwd),
        fixture_root().join(&d.workspace)
    );
    // Nothing was looked for yet.
    assert_eq!((desc.install.as_str(), desc.command.as_str()), ("", ""));
    assert!(desc.versions.is_empty());
    assert_eq!(a.config_path(), Path::new(&FX.config_path));
}

/// Its site cannot be reached here, so an install would fail.
#[tokio::test]
async fn a_hermes_i_installed_myself_is_run_as_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    seeded(&a, "", "");
    let program = a.programs.home().join(&HOME.hermes);
    let before = std::fs::read(&program).unwrap();
    a.prepare(&ProgressSink::discard()).await.unwrap();
    let programs = a.programs();
    assert!(programs.iter().all(|found| found.source == Source::Found));
    fake_home::assert_programs_of(RuntimeKind::Hermes, &programs);
    let desc = a.describe();
    assert_eq!(Path::new(&desc.install), program);
    let command = format!("{} {}", desc.install, FX.description.command_tail);
    assert_eq!(desc.command, command);
    assert_eq!(desc.versions[HERMES], HOME.versions[HERMES]);
    assert_eq!(std::fs::read(&program).unwrap(), before);
}

#[test]
fn write_files_adds_the_tool_server_to_an_owner_only_config() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter(tmp.path()).with_tools(endpoint.clone());
    a.write_files(&a.launch_now()).unwrap();
    let yaml = std::fs::read_to_string(a.config_path()).unwrap();
    assert_eq!(yaml, rendered(&a, Some(&endpoint)));
    let mode = a.config_path().metadata().unwrap().permissions().mode();
    let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
    assert_eq!(mode & 0o777, private);
    let rotated = ToolEndpoint::rotated_fixture();
    let a = adapter(tmp.path()).with_tools(rotated.clone());
    a.write_files(&a.launch_now()).unwrap();
    let yaml = std::fs::read_to_string(a.config_path()).unwrap();
    assert!(!yaml.contains(&endpoint.authorization()));
    assert!(yaml.contains(&rotated.authorization()));
}

#[test]
fn write_files_creates_folders_and_overwrites_the_config() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    let expected = rendered(&a, None);
    a.write_files(&a.launch_now()).unwrap();
    assert!(tmp.path().join(&FX.workspace_dir).is_dir());
    assert!(tmp.path().join(&FX.launch.locks).is_dir());
    assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
    std::fs::write(a.config_path(), &FX.stale_config).unwrap();
    a.write_files(&a.launch_now()).unwrap();
    assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), expected);
    let mut names: Vec<_> = std::fs::read_dir(a.config_path().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, FX.profile_files);
}

#[test]
fn import_spec_alternates_roles_in_order() {
    let f = &FX.import_spec;
    let spec = import_spec(&f.session_id, &f.cwd, &f.turns);
    assert_eq!(spec["session_id"], f.session_id.as_str());
    assert_eq!(spec["cwd"], f.cwd.as_str());
    assert_eq!(spec["source"], f.source.as_str());
    let call = &spec["import"];
    assert_eq!(call["method"], HERMES_SESSION.import.method);
    assert_eq!(call["operation"], HERMES_SESSION.import.operation);
    assert_eq!(call["imported_ids"], HERMES_SESSION.import.imported_ids);
    assert_eq!(call["expected_revision"], 0, "the session is new");
    let msgs = spec["turns"].as_array().unwrap();
    assert_eq!(msgs.len(), 2 * f.turns.len());
    let roles: Vec<_> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, f.roles);
    let contents: Vec<_> = msgs
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    let texts: Vec<&str> = f
        .turns
        .iter()
        .flat_map(|t| [t.user_text.as_str(), t.assistant_text.as_str()])
        .collect();
    assert_eq!(contents, texts);
    for (msg, want) in msgs.iter().zip(&f.timestamps) {
        assert_eq!(msg["timestamp"].as_f64().unwrap(), *want);
    }
    assert!(
        import_spec(&f.empty_session_id, &f.cwd, &[])["turns"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn message_uids_are_deterministic_unique_and_hermes_shaped() {
    let f = &FX.message_uids;
    let turns = &f.turns;
    let cwd = &FX.import_spec.cwd;
    let first = import_spec(&f.session_ids[0], cwd, turns);
    let second = import_spec(&f.session_ids[1], cwd, turns);
    let uids = |spec: &Value| -> Vec<String> {
        spec["turns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["message_uid"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(uids(&first), uids(&second));
    let mut unique = uids(&first);
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 2 * turns.len());
    for uid in uids(&first) {
        assert_eq!(uid.len(), f.hex_chars);
        assert!(
            uid.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }
    let roles = &FX.import_spec.roles;
    let t1 = &turns[0].turn_id;
    assert_eq!(uids(&first)[0], message_uid(t1, &roles[0]));
    assert_ne!(message_uid(t1, &roles[0]), message_uid(t1, &roles[1]));
}

#[test]
fn the_launch_runs_the_hermes_found_with_evys_profile_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.launch;
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let home = a.programs.home();
    let specs = a
        .launch_from(
            &fake_home::programs(home),
            &HookEndpoint::fixture(),
            &a.launch_now(),
        )
        .unwrap()
        .specs;
    for (spec, args) in [
        (&specs.gateway, &l.gateway_args),
        (&specs.attach, &l.attach_args),
        (&specs.acp, &l.acp_args),
    ] {
        assert_eq!(spec.program, home.join(&HOME.hermes));
        assert_eq!(&spec.args, args);
        assert_eq!(spec.cwd, tmp.path().join(&FX.workspace_dir));
        let value = |name: &str| spec.env_value(name).map(PathBuf::from);
        assert_eq!(value(&l.home_variable), Some(tmp.path().join(&l.data)));
        assert_eq!(value(&l.lock_variable), Some(tmp.path().join(&l.locks)));
        // Hermes puts launchers of its own in this home.
        assert_eq!(value(&l.computer_home), Some(home.to_owned()));
        for name in &l.absent {
            assert_eq!(value(name), None, "{name}");
        }
        for (name, want) in &l.fixed {
            assert_eq!(value(name), Some(PathBuf::from(want)), "{name}");
        }
    }
}

#[tokio::test]
async fn the_import_runs_on_hermes_own_python() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let programs = seeded(&a, "", "");
    a.create_folders().unwrap();
    let home = a.programs.home();
    let file = a.import_file(&FX.import_spec.session_id);
    let import = a.import_launch(&programs, &file).await.unwrap();
    assert_eq!(import.program, home.join(&HOME.hermes_python));
    let script = HERMES_SESSION.stdin_script.clone();
    assert_eq!(import.args, [script, file.display().to_string()]);
    let value = |name: &str| import.env_value(name).map(PathBuf::from);
    let names = &HERMES_SESSION.environment;
    let data = tmp.path().join(&FX.launch.data);
    assert_eq!(value(&names.home), Some(profile_dir(&data)));
    let source = home.join(&HOME.hermes_source);
    assert_eq!(value(&names.python_path), Some(source));
    let mark = native_tools::command_marks(&a.layout, RuntimeKind::Hermes);
    assert_eq!(import.env_value(&mark.variable), None);
}

/// A start may take only the ready timeout, so it never installs them.
#[tokio::test]
async fn evys_hermes_home_gets_its_dependencies_in_prepare_not_in_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = quick(tmp.path(), FX.readiness.startup_timeout);
    let home = a.programs.home();
    fake_home::put_browser_server(home);
    let version = &HOME.versions[HERMES];
    fake_home::put_hermes(home, version, &HOME.hermes_commits, "exit 1");
    let (result, _, _) = started(&a).await;
    failure(result);
    assert_eq!(pm_calls(&a), [""; 0]);

    a.prepare(&ProgressSink::discard()).await.unwrap();
    assert_eq!(pm_calls(&a), [HOME.hermes_install.as_str()]);
}

#[tokio::test]
async fn a_home_that_has_its_dependencies_is_not_prepared_again() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = crate::config::Settings::defaults;
    let a = hosted(tmp.path(), settings());
    let home = a.programs.home();
    fake_home::put_browser_server(home);
    let put = |version: &str| {
        fake_home::put_hermes(home, version, &HOME.hermes_commits, "");
    };
    put(&HOME.versions[HERMES]);
    let progress = ProgressSink::discard();
    a.prepare(&progress).await.unwrap();
    a.prepare(&progress).await.unwrap();
    hosted(tmp.path(), settings())
        .prepare(&progress)
        .await
        .unwrap();
    assert_eq!(pm_calls(&a).len(), 1);

    // Another version may need others, but Hermes starts on the old ones.
    put(&FX.prepare.updated_version);
    a.prepare(&progress).await.unwrap();
    a.prepare(&progress).await.unwrap();
    assert_eq!(pm_calls(&a).len(), 2);

    // A host that ended before it could say which version they are for installs them again.
    let record = &LAUNCH.dependencies.record;
    std::fs::remove_file(a.layout.hermes_data().join(record)).unwrap();
    a.prepare(&progress).await.unwrap();
    assert_eq!(pm_calls(&a).len(), 3);
}

#[tokio::test]
async fn dependencies_that_cannot_be_installed_fail_the_prepare() {
    let p = &FX.prepare;
    let version = &HOME.versions[HERMES];
    // The second one ends well, but leaves none.
    for (pm, why) in [(p.failing_pm.as_str(), p.said.as_str()), ("true", "")] {
        let tmp = tempfile::tempdir().unwrap();
        let a = hosted(tmp.path(), crate::config::Settings::defaults());
        fake_home::put_hermes(a.programs.home(), version, pm, "");
        for tries in 1..=2 {
            let failed = a.prepare(&ProgressSink::discard()).await.unwrap_err();
            let told = format!("{failed:#}");
            assert!(told.contains(&p.failure) && told.contains(why), "{told}");
            assert_eq!(pm_calls(&a).len(), tries);
        }
    }
}

#[tokio::test]
async fn the_staging_file_never_outlives_the_import() {
    let f = &FX.staging;
    let tmp = tempfile::tempdir().unwrap();
    let turns = [f.turn.clone()];
    let seen = tmp.path().join(&f.seen_file);
    let seen_path = seen.display().to_string();
    let ok = fill(&f.ok_script, &[("seen", &seen_path)]);
    for (session_id, script) in [
        (&f.ok_session_id, ok.as_str()),
        (&f.fail_session_id, f.fail_script.as_str()),
        (&f.slow_session_id, f.slow_script.as_str()),
    ] {
        let root = tmp.path().join(session_id);
        let a = hosted(&root, crate::config::Settings::defaults());
        let programs = seeded(&a, "", script);
        a.write_files(&a.launch_now()).unwrap();
        let staging = a.import_file(session_id);
        let mut import = Box::pin(a.import_with(&programs, session_id, &turns));
        if *session_id == f.ok_session_id {
            import.await.unwrap();
            assert!(
                std::fs::read_to_string(&seen)
                    .unwrap()
                    .contains(&f.recalled)
            );
        } else if *session_id == f.fail_session_id {
            let err = import.await.unwrap_err();
            assert!(err.to_string().contains(&f.fail_stderr), "{err:#}");
        } else {
            tokio::select! {
                _ = &mut import => panic!("the stalled import finished"),
                () = async {
                    waits::until("the staged chat", TIMING.timeout(), || staging.exists()).await;
                    waits::never("the staged chat goes", || !staging.exists()).await;
                } => {}
            }
            drop(import);
        }
        assert!(!staging.exists(), "{session_id}");
        let refused = a.import_with(&programs, "../x", &turns).await;
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("unsupported Hermes session id"), "{error}");
    }
}

/// A script the child did not take in whole is an error of its own only when the child's exit does
/// not explain it, and either error carries what the child said.
#[test]
fn an_import_script_that_was_not_handed_over_is_an_error() {
    use std::os::unix::process::ExitStatusExt as _;
    let said = &FX.staging.fail_stderr;
    let ended = |code: i32| std::process::Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: Vec::new(),
        stderr: said.clone().into_bytes(),
    };
    let broken = || Err(std::io::ErrorKind::BrokenPipe.into());
    imported("s", Ok(()), &ended(0)).unwrap();
    let unread = format!("{:#}", imported("s", broken(), &ended(0)).unwrap_err());
    assert!(unread.contains("handing the import script"), "{unread}");
    assert!(unread.contains(said), "{unread}");
    let failed = format!("{:#}", imported("s", broken(), &ended(1)).unwrap_err());
    assert!(failed.contains("failed (exit status: 1)"), "{failed}");
    assert!(failed.contains(said), "{failed}");
}

/// What stands where the staging file was cannot be deleted, so a copy of the chat may be left.
#[tokio::test]
async fn a_staging_file_that_cannot_be_removed_is_an_error() {
    let f = &FX.staging;
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let programs = seeded(&a, "", &f.kept_script);
    a.write_files(&a.launch_now()).unwrap();
    let import = a.import_with(&programs, &f.kept_session_id, std::slice::from_ref(&f.turn));
    let error = format!("{:#}", import.await.unwrap_err());
    assert!(error.contains("a copy of the chat is left"), "{error}");
}

/// `start`'s readiness loop, on tokio's paused clock: probes run one at a time, each a poll
/// after the last one ended, as many as the startup timeout allows; the attempt still
/// running at the deadline is cut short, and the error counts every attempt. A probe that
/// succeeds stops the loop there, and so does a gateway that stopped.
#[tokio::test(start_paused = true)]
async fn readiness_probes_are_sequential_and_a_poll_apart() {
    let r = &FX.readiness;
    let log = LogSink::discard();
    let failed = || anyhow!(r.probe_error.clone());
    for case in &r.never_ready {
        let started = Instant::now();
        // When each attempt started and, if it ran to its end, ended.
        let (starts, ends) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let (starts_ref, ends_ref) = (&starts, &ends);
        let result = until_ready(
            started,
            r.startup_timeout,
            r.poll,
            &log,
            move || async move {
                starts_ref.borrow_mut().push(started.elapsed());
                // A gateway that never answers holds the probe for its whole length.
                let answer = std::future::pending::<()>();
                assert!(tokio::time::timeout(case.probe, answer).await.is_err());
                ends_ref.borrow_mut().push(started.elapsed());
                Err(failed())
            },
            || async { None },
        )
        .await;
        let returned = started.elapsed();
        let (starts, ends) = (starts.into_inner(), ends.into_inner());
        let err = format!("{:#}", result.unwrap_err());
        assert_eq!(err, case.error);
        assert_eq!(returned, case.returned, "{err}");
        assert_eq!(starts.len(), case.attempts, "{err}");
        assert_eq!(
            starts.first(),
            Some(&Duration::ZERO),
            "the first probe starts at once"
        );
        // Only an attempt the deadline cut short has no end.
        let cut_short = usize::from(returned == r.startup_timeout);
        assert_eq!(ends.len() + cut_short, starts.len(), "{err}");
        for (start, end) in starts.iter().zip(&ends) {
            assert_eq!(
                end.checked_sub(*start),
                Some(case.probe),
                "a probe ran its full length"
            );
        }
        for (end, next) in ends.iter().zip(starts.iter().skip(1)) {
            let gap = next.checked_sub(*end).expect("probes overlapped");
            assert_eq!(gap, r.poll, "{starts:?} {ends:?}");
        }
    }

    let calls = Cell::new(0);
    let calls_ref = &calls;
    until_ready(
        Instant::now(),
        r.startup_timeout,
        r.poll,
        &log,
        move || async move {
            calls_ref.set(calls_ref.get() + 1);
            ensure!(calls_ref.get() == r.ready_on, failed());
            Ok(())
        },
        || async { None },
    )
    .await
    .unwrap();
    assert_eq!(calls.get(), r.ready_on);

    let calls = Cell::new(0);
    let calls_ref = &calls;
    let result = until_ready(
        Instant::now(),
        r.startup_timeout,
        r.poll,
        &log,
        move || async move {
            calls_ref.set(calls_ref.get() + 1);
            Err(failed())
        },
        move || async move {
            (calls_ref.get() == r.stopped_on).then(|| anyhow!(r.stopped_error.clone()))
        },
    )
    .await;
    assert_eq!(format!("{:#}", result.unwrap_err()), r.stopped_error);
    assert_eq!(calls.get(), r.stopped_on);
}

/// A start whose probe never answers fails with the readiness error and leaves nothing
/// running: the gateway, the probe the deadline cut short (in the gateway's group) and the
/// gateway's record are gone. Real processes; the loop's timing is checked on a paused
/// clock by `readiness_probes_are_sequential_and_a_poll_apart`.
#[tokio::test]
async fn readiness_failure_leaves_nothing_running() {
    let tmp = tempfile::tempdir().unwrap();
    let a = quick(tmp.path(), FX.readiness.startup_timeout);
    seeded(
        &a,
        &format!("{}{}", FX.fake_bin.gateway, FX.fake_bin.probe),
        "",
    );
    let (result, group, _) = started(&a).await;
    let err = failure(result);
    assert!(err.contains(&FX.not_ready), "{err}");
    assert_nothing_left(&a, group).await;
}

/// The gateway takes no client until ACP started, so the two run side by side. ACP starts
/// once, and answers whether or not the gateway takes clients: a start that never sees the
/// gateway do so fails and takes ACP with it. The ticket reaches no log.
#[tokio::test]
async fn acp_starts_once_while_the_gateway_becomes_ready() {
    let bin = &FX.fake_bin;
    // In time: then with the packaged timeout, so a slow machine still passes. Or never.
    let packaged = crate::config::Settings::defaults().hermes().ready_timeout;
    for (ready, timeout) in [
        (&bin.acp_started, packaged),
        (&bin.never, FX.readiness.startup_timeout),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let a = quick(tmp.path(), timeout);
        let attach = fill(&bin.attach, &[("ticket", &bin.ticket), ("ready", ready)]);
        seeded(&a, &format!("{}{attach}{}", bin.gateway, bin.acp), "");
        let (result, group, logged) = started(&a).await;
        if ready == &bin.never {
            let err = failure(result);
            assert!(err.contains(&FX.not_ready), "{err}");
            assert!(!err.contains(&bin.ticket), "{err}");
        } else {
            let runtime = result.unwrap();
            let starts = std::fs::read_to_string(a.workspace().join("acps")).unwrap();
            assert_eq!(starts.lines().count(), 1);
            drop(runtime);
            a.stop().await.unwrap();
        }
        assert!(!logged.contains(&bin.ticket), "{logged}");
        assert_nothing_left(&a, group).await;
    }
}

/// Puts a Hermes of `version` whose gateway takes clients in the home of `a`.
fn put_running(a: &HermesAdapter, version: &str) {
    let bin = &FX.fake_bin;
    let ready = [("ticket", bin.ticket.as_str()), ("ready", &bin.acp_started)];
    let runs = format!("{}{}{}", bin.gateway, fill(&bin.attach, &ready), bin.acp);
    seeded(a, "", "");
    fake_home::put_hermes(a.programs.home(), version, &HOME.hermes_commits, &runs);
}

#[tokio::test]
async fn an_older_hermes_runs_without_session_close() {
    let packaged = crate::config::Settings::defaults().hermes().ready_timeout;
    for (version, closes) in [("0.20.5", false), ("1.0.7", false), ("1.0.8", true)] {
        let tmp = tempfile::tempdir().unwrap();
        let a = quick(tmp.path(), packaged);
        put_running(&a, version);
        a.prepare(&ProgressSink::discard()).await.unwrap();
        // It has the `pm` command from 1.0.0 on.
        assert_eq!(pm_calls(&a).is_empty(), version == "0.20.5");
        let features = a.describe().features;
        assert_eq!(features.has(Feature::SessionClose), closes, "{version}");
        assert!(!features.has(Feature::Steering), "{version}");
        let (result, group, _) = started(&a).await;
        let runtime = result.unwrap();
        a.discard_session(&runtime.conn, "s").await;
        let asked = std::fs::read_to_string(a.workspace().join("closed"));
        assert_eq!(asked.is_ok(), closes, "{version}: {asked:?}");
        drop(runtime);
        a.stop().await.unwrap();
        assert_nothing_left(&a, group).await;
    }
}

/// Nothing is started, and no dependencies are installed for it.
#[tokio::test]
async fn a_copy_too_old_to_load_sessions_fails_and_names_its_version() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    seeded(&a, "", "");
    fake_home::put_hermes(a.programs.home(), "0.8.9", &HOME.hermes_commits, "");
    let program = a.programs.home().join(&HOME.hermes);
    let says = format!(
        "Hermes at {} is version 0.8.9, and EVY needs 0.9.0 or later",
        program.display()
    );
    let prepared = a.prepare(&ProgressSink::discard()).await.unwrap_err();
    let start = a.start(LogSink::discard(), HookEndpoint::fixture()).await;
    for error in [prepared, start.unwrap_err()] {
        assert_eq!(error.to_string(), says);
        let unfit = error.downcast_ref::<UnfitInstall>().expect("typed");
        assert_eq!(unfit.why, Unfit::TooOld(says.clone()));
    }
    assert_eq!(pm_calls(&a), [""; 0]);
    assert!(a.gateway.lock().await.is_none());
}

/// Hermes' folder may hold the owner's own profile, so what the engine condemns stays there, for its
/// installer to update.
#[tokio::test]
async fn a_condemned_hermes_stays_and_counts_as_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = crate::config::Settings::defaults;
    let a = hosted(tmp.path(), settings());
    seeded(&a, "", "");
    fake_home::installed_by_evy(&config_in(tmp.path()), HERMES, &HOME.versions[HERMES]);
    a.prepare(&ProgressSink::discard()).await.unwrap();
    a.condemn_install().await.unwrap();
    let home = a.programs.home();
    for place in [&HOME.hermes, &HOME.hermes_python, &HOME.node] {
        assert!(home.join(place).exists(), "{place}");
    }
    let next = hosted(tmp.path(), settings());
    let missing = next.programs.for_start().await.unwrap_err();
    assert!(
        missing.to_string().contains("not installed yet"),
        "{missing:#}"
    );
}

#[tokio::test]
async fn a_gateway_that_cannot_be_recorded_fails_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = quick(tmp.path(), FX.readiness.startup_timeout);
    seeded(&a, &FX.fake_bin.gateway, "");
    block_atomic_write(&a.record_path());
    let (result, group, _) = started(&a).await;
    let err = failure(result);
    assert!(err.contains("recording the Hermes gateway"), "{err}");
    assert_nothing_left(&a, group).await;
}

/// An adapter that polls as often and stops as fast as the fixture says.
fn quick(root: &Path, ready_timeout: Duration) -> HermesAdapter {
    let r = &FX.readiness;
    let settings = crate::config::Settings::defaults_with(|o| {
        o.timing.hermes.ready_retry = r.poll;
        o.timing.hermes.ready_timeout = ready_timeout;
        o.timing.hermes.stop_timeout = r.stop_timeout;
    })
    .unwrap();
    hosted(root, settings)
}

fn failure(result: Result<StartedRuntime>) -> String {
    format!("{:#}", result.expect_err("the start fails"))
}

async fn assert_nothing_left(a: &HermesAdapter, group: KillsGroup) {
    assert!(a.gateway.lock().await.is_none());
    assert!(!a.record_path().exists(), "the gateway's record is gone");
    assert!(
        !group_alive(group.0),
        "the gateway and what ran in its group are gone"
    );
}

#[tokio::test]
async fn cleanup_ends_a_gateway_left_by_a_crashed_host() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(&FX.host.name);
    let crashed = hosted(&root, crate::config::Settings::defaults());
    let programs = seeded(&crashed, &FX.fake_bin.gateway, "");
    let Launch { specs, .. } = crashed
        .launch_from(&programs, &HookEndpoint::fixture(), &crashed.launch_now())
        .unwrap();
    let mut gateway = crashed.run_gateway(&specs.gateway).unwrap();
    let group = gateway.group;
    (ProcessRecord::new(group, &LAUNCH.marker).unwrap())
        .write(&crashed.record_path())
        .unwrap();
    let _gateway = KillsGroup(group);
    tokio::spawn(async move {
        gateway.child.wait().await.unwrap();
    });
    drop(crashed);

    let next = hosted(&root, crate::config::Settings::defaults());
    assert!(group_alive(group));
    next.cleanup(LogSink::discard()).await.unwrap();
    assert!(!group_alive(group), "the gateway was ended");
    assert!(!next.record_path().exists());
}

/// The groups add their toolsets.
#[test]
fn every_launch_runs_the_gateway_with_this_launchs_token() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = HookEndpoint::fixture();
    let all = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];
    for groups in [&all[..], &[ToolGroup::Browser]] {
        let settings = crate::config::Settings::defaults()
            .with_native_tools(RuntimeKind::Hermes, groups)
            .unwrap();
        let a = hosted(tmp.path(), settings);
        let programs = seeded(&a, "", "");
        let launch = a.launch_now();
        let Launch { specs, .. } = a.launch_from(&programs, &hook, &launch).unwrap();
        for spec in [&specs.gateway, &specs.acp] {
            for (name, value) in hook.env() {
                assert_eq!(spec.env_value(&name), Some(std::ffi::OsStr::new(&value)));
            }
        }
        let profile: Value =
            serde_saphyr::from_str(&std::fs::read_to_string(a.config_path()).unwrap()).unwrap();
        let mut toolsets = native_tools::hermes_toolsets(groups);
        toolsets.push(launch.browser.name);
        assert_eq!(profile["platform_toolsets"]["acp"], json!(toolsets));
    }
}

#[tokio::test]
async fn a_plugin_that_cannot_be_written_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let programs = seeded(&a, &FX.fake_bin.gateway, "");
    let plugins = profile_dir(&a.layout.hermes_data()).join(&FX.plugins_dir);
    std::fs::create_dir_all(plugins.parent().unwrap()).unwrap();
    std::fs::write(&plugins, "").unwrap();
    assert!(
        a.launch_from(&programs, &HookEndpoint::fixture(), &a.launch_now())
            .is_err()
    );
    assert!(
        a.start(LogSink::discard(), HookEndpoint::fixture())
            .await
            .is_err()
    );
    assert!(a.gateway.lock().await.is_none());
    assert!(!a.record_path().exists());
}

#[tokio::test]
async fn a_command_mark_that_cannot_be_written_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    seeded(&a, &FX.fake_bin.gateway, "");
    let dir = a.layout.runtime_dir(RuntimeKind::Hermes);
    std::fs::remove_dir_all(&dir).unwrap();
    // Nothing to read or remove there, so only writing the mark fails.
    std::os::unix::fs::symlink(tmp.path().join("missing"), &dir).unwrap();
    let error = (a.start(LogSink::discard(), HookEndpoint::fixture()).await)
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("preparing EVY's command mark"),
        "{error:#}"
    );
    assert!(a.gateway.lock().await.is_none());
}

#[test]
fn every_launch_carries_its_own_mark_and_the_owners_home() {
    let tmp = tempfile::tempdir().unwrap();
    let groups = adapter(tmp.path()).launch_now();
    // On the owner's computer itself, with no folder standing for it.
    let mut config = config_in(tmp.path());
    config.install_home = None;
    let a = HermesAdapter::for_owner(&config, owner());
    let programs = fake_home::programs(tmp.path());
    let place = native_tools::command_marks(&a.layout, RuntimeKind::Hermes);
    let mut values = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let launch = a
            .launch_from(&programs, &HookEndpoint::fixture(), &groups)
            .unwrap();
        let value = std::fs::read_to_string(&place.path).unwrap();
        let home = &FX.launch.computer_home;
        for spec in [&launch.specs.gateway, &launch.specs.acp] {
            let set = |name: &str| spec.env_value(name).unwrap();
            assert_eq!(set(&place.variable), value.as_str());
            assert_eq!(set(home), FX.launch.host_env[home].as_str());
        }
        values.insert(value);
    }
    assert_eq!(values.len(), 2);
}
