use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::sync::LazyLock;

use evy_contracts::runtime_names::{Feature, ToolGroup};
use serde_json::{Value, json};

use super::import::{import_spec, imported, message_uid};
use super::*;
use crate::acp::{Unfit, UnfitInstall};
use crate::runtime::browser::idle_target;
use crate::runtime::files::block_atomic_write;
use crate::runtime::process::ProcessRecord;
use crate::runtime::tests::{KillsGroup, in_install, started};
use evy_test_support::environment;
use evy_test_support::timing::TIMING;
use evy_test_support::waits;

impl HermesAdapter {
    fn launch_now(&self) -> LaunchGroups {
        self.native.now(&self.installer)
    }
}

/// `config/fixtures/host/hermes.json`. `{install}` and `{seen}` are filled in by the tests.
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

/// Fake import scripts, run as the install's Python (`$1` is `-`, `$2` the import file).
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
    installs: String,
    workspace: String,
    command_tail: String,
}

/// The launch of a seeded install; `{install}` is its folder, other paths are below the
/// data folder.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchCase {
    host_env: BTreeMap<String, String>,
    /// The host variable Hermes keeps (its real home).
    kept_home: String,
    absent: Vec<String>,
    home_variable: String,
    data: String,
    lock_variable: String,
    locks: String,
    fixed: BTreeMap<String, String>,
    bin: String,
    source: String,
    gateway_args: Vec<String>,
    attach_args: Vec<String>,
    acp_args: Vec<String>,
}

/// A fake `hermes`: the gateway waits for SIGTERM (and exits 1, as Hermes does); anything
/// else is a readiness probe that never answers ACP and runs until it is stopped.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FakeBin {
    shell: String,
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
    mode: String,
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
    HostConfig::new(&FX.host.name, root, idle_target(root))
}

fn adapter(root: &Path) -> HermesAdapter {
    HermesAdapter::new(&config_in(root))
}

fn fixture_root() -> &'static Path {
    Path::new(&FX.host.data_dir)
}

fn hosted(root: &Path, settings: crate::config::Settings) -> HermesAdapter {
    let mut vars: Vec<(OsString, OsString)> = FX
        .launch
        .host_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    vars.push(("PATH".into(), environment::search_path()));
    let config = config_in(root).with_settings(settings);
    let installer = Installer::new(
        config.layout().installs_dir(),
        &config.settings,
        install::HostEnvironment::from_vars(vars),
    );
    HermesAdapter::new(&config).with_installer(installer)
}

fn seeded(a: &HermesAdapter, hermes: &str, python: &str) -> Installed {
    use std::os::unix::fs::PermissionsExt as _;
    let installed = a
        .installer
        .seed(install::packaged(RuntimeKind::Hermes).unwrap());
    crate::runtime::browser::seed_server(&a.installer);
    let bin = installed.path(&LAUNCH.bin, &[]).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let mode = u32::from_str_radix(&FX.fake_bin.mode, 8).unwrap();
    for (name, script) in [(&LAUNCH.executable, hermes), (&LAUNCH.python, python)] {
        let path = bin.join(name);
        std::fs::write(&path, format!("{}{script}", FX.fake_bin.shell)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    installed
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
    assert!(Path::new(&desc.install).starts_with(fixture_root().join(&d.installs)));
    assert!(desc.command.ends_with(&d.command_tail), "{}", desc.command);
    assert_eq!(a.config_path(), Path::new(&FX.config_path));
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
fn the_launch_keeps_hermes_in_the_data_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.launch;
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let installed = seeded(&a, "", "");
    let specs = a
        .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
        .unwrap()
        .specs;
    let bin = in_install(&l.bin, &installed);
    assert_eq!(specs.gateway.program, bin.join(&LAUNCH.executable));
    assert_eq!(specs.gateway.args, l.gateway_args);
    assert_eq!(specs.acp.program, bin.join(&LAUNCH.executable));
    assert_eq!(specs.acp.args, l.acp_args);
    assert_eq!(specs.attach.program, bin.join(&LAUNCH.executable));
    assert_eq!(specs.attach.args, l.attach_args);
    for spec in [&specs.gateway, &specs.acp] {
        assert_eq!(spec.cwd, tmp.path().join(&FX.workspace_dir));
        let value = |name: &str| spec.env_value(name).map(PathBuf::from);
        assert_eq!(value(&l.home_variable), Some(tmp.path().join(&l.data)));
        assert_eq!(value(&l.lock_variable), Some(tmp.path().join(&l.locks)));
        assert_eq!(
            value(&l.kept_home),
            l.host_env.get(&l.kept_home).map(PathBuf::from)
        );
        for name in &l.absent {
            assert_eq!(value(name), None, "{name}");
        }
        for (name, want) in &l.fixed {
            assert_eq!(value(name), Some(PathBuf::from(want)), "{name}");
        }
        let path = spec.env_value("PATH").unwrap();
        assert_eq!(std::env::split_paths(path).next(), Some(bin.clone()));
    }
    let file = a.import_file(&FX.import_spec.session_id);
    let import = a.import_launch(&installed, &file).unwrap();
    assert_eq!(import.program, bin.join(&LAUNCH.python));
    assert_eq!(
        import.args,
        [
            HERMES_SESSION.stdin_script.clone(),
            file.display().to_string()
        ]
    );
    let value = |name: &str| import.env_value(name).map(PathBuf::from);
    assert_eq!(
        value(&HERMES_SESSION.environment.home),
        Some(profile_dir(&tmp.path().join(&l.data)))
    );
    assert_eq!(
        value(&HERMES_SESSION.environment.python_path),
        Some(in_install(&l.source, &installed))
    );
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
        let installed = seeded(&a, "", script);
        a.write_files(&a.launch_now()).unwrap();
        let staging = a.import_file(session_id);
        let mut import = Box::pin(a.import_with(&installed, session_id, &turns));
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
        let refused = a.import_with(&installed, "../x", &turns).await;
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
    let installed = seeded(&a, "", &f.kept_script);
    a.write_files(&a.launch_now()).unwrap();
    let import = a.import_with(
        &installed,
        &f.kept_session_id,
        std::slice::from_ref(&f.turn),
    );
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

/// The gateway is stopped with the start that failed. The install stays until the engine condemns
/// it.
#[tokio::test]
async fn an_acp_that_cannot_load_sessions_is_unfit_and_can_be_condemned() {
    let bin = &FX.fake_bin;
    let tmp = tempfile::tempdir().unwrap();
    let packaged = crate::config::Settings::defaults().hermes().ready_timeout;
    let a = quick(tmp.path(), packaged);
    let attach = fill(
        &bin.attach,
        &[("ticket", &bin.ticket), ("ready", &bin.never)],
    );
    let acp = bin.acp.replace("loadSession", "other");
    seeded(&a, &format!("{}{attach}{acp}", bin.gateway), "");
    a.installed().unwrap();
    let (result, group, _) = started(&a).await;
    let error = result.expect_err("the start fails");
    let unfit = error.downcast_ref::<UnfitInstall>().expect("typed");
    assert_eq!(unfit.why, Unfit::Lacks(Feature::SessionLoad));
    assert_nothing_left(&a, group).await;
    a.installed().unwrap();
    a.condemn_install().await.unwrap();
    a.installed().unwrap_err();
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
        !process::group_alive(group.0),
        "the gateway and what ran in its group are gone"
    );
}

#[tokio::test]
async fn cleanup_ends_a_gateway_left_by_a_crashed_host() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(&FX.host.name);
    let crashed = hosted(&root, crate::config::Settings::defaults());
    let installed = seeded(&crashed, &FX.fake_bin.gateway, "");
    let Launch { specs, .. } = crashed
        .launch_from(&installed, &HookEndpoint::fixture(), &crashed.launch_now())
        .unwrap();
    let mut gateway = crashed.run_gateway(&specs.gateway).unwrap();
    let group = gateway.group;
    (ProcessRecord::new(group, path_text(installed.dir()).unwrap()).unwrap())
        .write(&crashed.record_path())
        .unwrap();
    let _gateway = KillsGroup(group);
    tokio::spawn(async move {
        gateway.child.wait().await.unwrap();
    });
    drop(crashed);

    let next = hosted(&root, crate::config::Settings::defaults());
    assert!(process::group_alive(group));
    next.cleanup(LogSink::discard()).await.unwrap();
    assert!(!process::group_alive(group), "the gateway was ended");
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
        let installed = seeded(&a, "", "");
        let launch = a.launch_now();
        let Launch { specs, .. } = a.launch_from(&installed, &hook, &launch).unwrap();
        let bin = in_install(&FX.launch.bin, &installed);
        assert_eq!(specs.gateway.program, bin.join(&LAUNCH.executable));
        assert_eq!(specs.gateway.args, LAUNCH.gateway);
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
    let installed = seeded(&a, &FX.fake_bin.gateway, "");
    let plugins = profile_dir(&a.layout.hermes_data()).join(&FX.plugins_dir);
    std::fs::create_dir_all(plugins.parent().unwrap()).unwrap();
    std::fs::write(&plugins, "").unwrap();
    assert!(
        a.launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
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
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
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
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    let installed = seeded(&a, "", "");
    let place = native_tools::command_marks(&a.layout, RuntimeKind::Hermes);
    let mut values = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let launch = a
            .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
            .unwrap();
        let value = std::fs::read_to_string(&place.path).unwrap();
        let owner = &FX.launch.host_env[&FX.launch.kept_home];
        for spec in [&launch.specs.gateway, &launch.specs.acp] {
            let set = |name: &str| spec.env_value(name).unwrap();
            assert_eq!(set(&place.variable), value.as_str());
            assert_eq!(set(&FX.launch.kept_home), owner.as_str());
        }
        values.insert(value);
    }
    assert_eq!(values.len(), 2);
    let import = a.import_launch(&installed, tmp.path()).unwrap();
    assert_eq!(import.env_value(&place.variable), None);
}
