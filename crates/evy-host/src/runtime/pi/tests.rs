use std::sync::LazyLock;

use evy_contracts::fill;
use evy_contracts::runtime_names::{Feature, ToolGroup};
use evy_test_support::environment;
use serde::Deserialize;

use super::*;
use crate::acp::{Unfit, UnfitInstall};
use crate::runtime::browser::idle_target;
use crate::runtime::files::block_atomic_write;
use crate::runtime::process::ProcessRecord;
use crate::runtime::tests::{in_install, started};
use serde_json::json;

impl PiAdapter {
    fn launch_now(&self) -> LaunchGroups {
        self.native.now(&self.installer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    host: HostFixture,
    import_path: ImportPath,
    layout: Layout,
    /// Octal permission bits of the owner-only MCP config.
    private_mode: String,
    stale_files: StaleFiles,
    model_override: ModelOverride,
    import: Import,
    native: Native,
    session_ids: SessionIds,
    launch: LaunchCase,
}

/// The launch of a pre-seeded install; `{install}` is its folder, other paths are below the
/// data folder.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchCase {
    installs: String,
    program: String,
    /// What the launcher gives Node to run as Pi.
    pi_cli: String,
    /// In place of `program`: leaves a process running in its group, and exits on the first
    /// ACP request, having copied its record to `recorded` in the workspace.
    fake_program: String,
    /// In place of `program`: answers `initialize` as a pi-acp without steering, then waits.
    bare_program: String,
    args: Vec<String>,
    path_first: Vec<String>,
    home: String,
    agent: String,
    workspace: String,
    env: BTreeMap<String, String>,
    host_env: BTreeMap<String, String>,
    absent: Vec<String>,
    passed: Vec<String>,
    command_tail: String,
    not_installed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFixture {
    name: String,
    data_dir: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportPath {
    session_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    agent: String,
    sessions: String,
    workspace: String,
    mcp: String,
    system: String,
    settings: String,
    models: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StaleFiles {
    mcp: String,
    settings: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelOverride {
    variable: String,
    model: String,
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    session_id: String,
    turn: HistoryTurn,
    recalled: String,
    header_prefix: String,
    cwd_field: String,
    lines: usize,
    refused_ids: Vec<String>,
}

/// Pi's own session files; `{sid}` is the session id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Native {
    dir: String,
    session_id: String,
    file: String,
    header: String,
    decoy_file: String,
    decoy_header: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionIds {
    valid: Vec<String>,
    invalid: Vec<String>,
    /// Repeated up to (and past) the length limit.
    filler: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../../config/fixtures/host/pi.json")).unwrap()
});

fn config_in(root: &Path) -> HostConfig {
    HostConfig::new(&FX.host.name, root, idle_target(root))
}

fn adapter() -> PiAdapter {
    let h = &FX.host;
    PiAdapter::new(&config_in(Path::new(&h.data_dir)))
}

fn adapter_in(root: &Path) -> PiAdapter {
    PiAdapter::new(&config_in(root))
}

#[test]
fn names_and_description() {
    let l = &FX.launch;
    let a = adapter();
    let d = a.describe();
    let data = Path::new(&FX.host.data_dir);
    assert_eq!(d.kind, RuntimeKind::Pi);
    assert_eq!(Path::new(&d.session_cwd), data.join(&l.workspace));
    assert!(Path::new(&d.install).starts_with(data.join(&l.installs)));
    assert!(d.command.ends_with(&l.command_tail), "{}", d.command);
    assert_eq!(a.kind(), RuntimeKind::Pi);
    assert_eq!(
        adapter().import_path(&FX.import_path.session_id),
        Path::new(&FX.import_path.path)
    );
}

/// An adapter below `root` whose host process has the fixture's environment, and the install
/// it would launch (pre-seeded: nothing is downloaded).
fn launching(root: &Path) -> (PiAdapter, Installed) {
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = FX
        .launch
        .host_env
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    vars.push(("PATH".into(), environment::search_path()));
    let config = config_in(root);
    let installer = Installer::new(
        config.layout().installs_dir(),
        &config.settings,
        install::HostEnvironment::from_vars(vars),
    );
    let a = PiAdapter::new(&config).with_installer(installer);
    let plan = install::packaged(RuntimeKind::Pi).unwrap();
    let installed = Installed::unchecked(plan, &plan.dir(&config.layout().installs_dir())).unwrap();
    (a, installed)
}

#[test]
fn the_launch_keeps_pi_in_the_data_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.launch;
    let (a, installed) = launching(tmp.path());
    let Launch { spec, .. } = a
        .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
        .unwrap();
    let at = |t: &str| in_install(t, &installed);
    assert_eq!(spec.program, at(&l.program));
    let args: Vec<PathBuf> = spec.args.iter().map(PathBuf::from).collect();
    assert_eq!(args, l.args.iter().map(|a| at(a)).collect::<Vec<_>>());
    assert_eq!(spec.cwd, tmp.path().join(&l.workspace));
    assert!(spec.cwd.is_dir());
    let value = |name: &str| {
        spec.env_value(name)
            .map(|v| v.to_string_lossy().into_owned())
    };
    assert_eq!(
        value("HOME").map(PathBuf::from),
        Some(tmp.path().join(&l.home))
    );
    assert_eq!(
        value("PI_CODING_AGENT_DIR").map(PathBuf::from),
        Some(tmp.path().join(&l.agent))
    );
    assert_eq!(a.agent_dir(), tmp.path().join(&l.agent));
    assert_eq!(
        value("PI_ACP_PI_COMMAND").map(PathBuf::from),
        Some(a.launcher_path())
    );
    assert_eq!(value("EVY_PI_CLI").map(PathBuf::from), Some(at(&l.pi_cli)));
    let mark = a.command_marks();
    assert_eq!(
        value(&mark.variable),
        std::fs::read_to_string(&mark.path).ok()
    );
    for (name, want) in &l.env {
        assert_eq!(value(name).as_deref(), Some(want.as_str()), "{name}");
    }
    for name in &l.absent {
        assert_eq!(value(name), None, "{name}");
    }
    for name in &l.passed {
        assert_eq!(value(name), l.host_env.get(name).cloned(), "{name}");
    }
    let path: Vec<PathBuf> = std::env::split_paths(&value("PATH").unwrap()).collect();
    let first: Vec<PathBuf> = l.path_first.iter().map(|p| at(p)).collect();
    assert_eq!(path[..first.len()], first[..]);
}

#[tokio::test]
async fn a_start_without_an_install_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, _) = launching(tmp.path());
    let error = a
        .start(LogSink::discard(), HookEndpoint::fixture())
        .await
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains(&FX.launch.not_installed),
        "{error:#}"
    );
    assert!(a.group.lock().unwrap().is_none());
}

#[test]
fn writes_the_tool_server_into_an_owner_only_mcp_config() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter_in(tmp.path()).with_tools(endpoint.clone());
    let path = tmp.path().join(&FX.layout.agent).join(&FX.layout.mcp);
    // A file left by an earlier launch is replaced, not merged.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &FX.stale_files.mcp).unwrap();
    a.write_config(&a.launch_now(), None).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    let hook = native_tools::write_pi_hook(&a.layout).unwrap();
    let expected =
        profiles::render_pi(&a.model, Some(&endpoint), &a.launch_now(), &hook, None).unwrap();
    assert_eq!(written, expected.mcp_json);
    let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
    assert_eq!(
        path.metadata().unwrap().permissions().mode() & 0o777,
        private
    );
}

#[test]
fn writes_config_and_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.layout;
    let a = adapter_in(tmp.path());
    a.write_config(&a.launch_now(), None).unwrap();
    let agent = tmp.path().join(&l.agent);
    assert!(agent.join(&l.sessions).is_dir());
    assert!(tmp.path().join(&l.workspace).is_dir());
    let hook = native_tools::write_pi_hook(&a.layout).unwrap();
    let expected = profiles::render_pi(&a.model, None, &a.launch_now(), &hook, None).unwrap();
    assert_eq!(
        std::fs::read_to_string(agent.join(&l.system)).unwrap(),
        expected.system_md
    );
    // EVY-managed: overwritten on every start.
    std::fs::write(agent.join(&l.settings), &FX.stale_files.settings).unwrap();
    a.write_config(&a.launch_now(), None).unwrap();
    assert_eq!(
        std::fs::read_to_string(agent.join(&l.settings)).unwrap(),
        expected.settings_json
    );
    assert_eq!(
        std::fs::read_to_string(agent.join(&l.models)).unwrap(),
        expected.models_json
    );
}

#[tokio::test]
async fn import_records_the_configured_model() {
    let tmp = tempfile::tempdir().unwrap();
    let o = &FX.model_override;
    let settings = crate::config::Settings::resolve(&crate::config::Environment::from_pairs([(
        o.variable.as_str(),
        o.model.as_str(),
    )]))
    .unwrap();
    let a = PiAdapter::new(&config_in(tmp.path()).with_settings(settings));
    a.import_history(&o.session_id, &[]).await.unwrap();
    let text = std::fs::read_to_string(a.import_path(&o.session_id)).unwrap();
    let change: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(change["modelId"], o.model.as_str());
    assert_eq!(change["provider"], profiles::pi_provider().name.as_str());
}

#[tokio::test]
async fn import_writes_a_new_file_only() {
    let tmp = tempfile::tempdir().unwrap();
    let i = &FX.import;
    let a = adapter_in(tmp.path());
    let turns = vec![i.turn.clone()];
    a.import_history(&i.session_id, &turns).await.unwrap();
    let text = std::fs::read_to_string(a.import_path(&i.session_id)).unwrap();
    assert!(text.starts_with(&i.header_prefix));
    let workspace = a.workspace();
    let cwd = fill(&i.cwd_field, &[("workspace", workspace.to_str().unwrap())]);
    assert!(text.contains(&cwd), "{text}");
    assert!(text.contains(&i.recalled));
    assert_eq!(text.lines().count(), i.lines);
    assert!(a.import_history(&i.session_id, &turns).await.is_err());
    for refused in &i.refused_ids {
        assert!(
            a.import_history(refused, &turns).await.is_err(),
            "{refused:?}"
        );
    }
}

#[test]
fn finds_native_session_files_by_header() {
    let n = &FX.native;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(&n.dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sid = n.session_id.as_str();
    let native = dir.join(fill(&n.file, &[("sid", sid)]));
    std::fs::write(&native, fill(&n.header, &[("sid", sid)])).unwrap();
    // Same id in the name, different header: not ours.
    std::fs::write(
        dir.join(fill(&n.decoy_file, &[("sid", sid)])),
        &n.decoy_header,
    )
    .unwrap();
    let mut found = Vec::new();
    find_session_files(tmp.path(), sid, &mut found);
    assert_eq!(found, vec![native]);
}

/// Imports take ids up to the shared limit, and only such ids are found for discarding. Pi
/// itself reopens a session by the id in its file header, so reopening checks no length.
#[tokio::test]
async fn session_id_lengths_for_import_and_discard() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let id = |len: usize| FX.session_ids.filler.repeat(len);
    let max = a.lifecycle.session_id_bytes;
    a.import_history(&id(max), &[]).await.unwrap();
    assert!(a.import_history(&id(max + 1), &[]).await.is_err());
    std::fs::write(a.import_path(&id(max + 1)), b"").unwrap();
    let lookup = a.session_lookup(&id(max)).expect("a findable id");
    assert_eq!(lookup(), vec![a.import_path(&id(max))]);
    assert!(a.session_lookup(&id(max + 1)).is_none());
    assert!(a.import_path(&id(max + 1)).exists());
}

#[test]
fn session_id_check() {
    let ids = &FX.session_ids;
    let max = adapter().lifecycle.session_id_bytes;
    for ok in &ids.valid {
        assert!(valid_session_id(ok, max), "{ok:?}");
    }
    assert!(valid_session_id(&ids.filler.repeat(max), max));
    let too_long = ids.filler.repeat(max + 1);
    for bad in ids.invalid.iter().chain([&too_long]) {
        assert!(!valid_session_id(bad, max), "{bad:?}");
    }
}

fn with_groups(root: &Path, plain: &PiAdapter, groups: &[ToolGroup]) -> PiAdapter {
    let settings = crate::config::Settings::defaults()
        .with_native_tools(RuntimeKind::Pi, groups)
        .unwrap();
    let config = config_in(root).with_settings(settings);
    PiAdapter::new(&config).with_installer(plain.installer.clone())
}

/// Every launch gives pi-acp this launch's address and token; the enabled groups' built-in
/// tools are Pi's default tools.
#[test]
fn every_launch_passes_this_launchs_address_and_token() {
    let tmp = tempfile::tempdir().unwrap();
    let (plain, installed) = launching(tmp.path());
    let read = |file: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(plain.agent_dir().join(file)).unwrap())
            .unwrap()
    };
    let hook = HookEndpoint::fixture();
    let all = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];
    for groups in [&all[..], &[ToolGroup::Browser]] {
        let a = with_groups(tmp.path(), &plain, groups);
        let Launch { spec, .. } = a.launch_from(&installed, &hook, &a.launch_now()).unwrap();
        for (name, value) in hook.env() {
            assert_eq!(spec.env_value(&name), Some(std::ffi::OsStr::new(&value)));
        }
        let settings = read(&PI_SESSION.layout.settings);
        assert_eq!(
            settings["defaultTools"],
            json!(native_tools::builtin_tools(RuntimeKind::Pi, groups))
        );
    }
}

#[tokio::test]
async fn a_start_without_the_browser_server_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, _) = launching(tmp.path());
    a.installer
        .seed(install::packaged(RuntimeKind::Pi).unwrap());
    let error = a
        .start(LogSink::discard(), HookEndpoint::fixture())
        .await
        .unwrap_err();
    let missing = a.native.for_start(&a.installer).await.unwrap_err();
    assert_eq!(format!("{error:#}"), format!("{missing:#}"));
    assert!(a.group.lock().unwrap().is_none());
}

/// Writes `text` as a program where `template` names it in the install.
fn place_executable(template: &str, text: &str, installed: &Installed) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = in_install(template, installed);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `launching`, with the fixture's `fake_program` in place of Node.
fn launching_fake(root: &Path) -> PiAdapter {
    let (a, installed) = launching(root);
    a.installer
        .seed(install::packaged(RuntimeKind::Pi).unwrap());
    crate::runtime::browser::seed_server(&a.installer);
    place_executable(&FX.launch.program, &FX.launch.fake_program, &installed);
    a
}

/// Without its record a crashed host's pi-acp could not be ended, so the start fails and
/// ends it.
#[tokio::test]
async fn a_pi_that_cannot_be_recorded_fails_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path());
    block_atomic_write(&a.record_path());
    let (result, group, _) = started(&a).await;
    let error = format!("{:#}", result.expect_err("the start fails"));
    assert!(error.contains("recording pi-acp"), "{error}");
    assert!(!process::group_alive(group.0));
    assert!(a.group.lock().unwrap().is_none());
    assert!(!a.record_path().exists());
}

/// pi-acp is on record before it is asked anything, and a failed handshake ends all of its
/// group, not only pi-acp.
#[tokio::test]
async fn a_failed_handshake_leaves_nothing_running() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path());
    let (result, group, _) = started(&a).await;
    let error = format!("{:#}", result.expect_err("the start fails"));
    assert!(error.contains("starting Pi"), "{error}");
    let recorded = ProcessRecord::read(&a.workspace().join("recorded")).unwrap();
    assert_eq!(recorded.pid, group.0);
    assert!(!process::group_alive(group.0));
    assert!(a.group.lock().unwrap().is_none());
    assert!(!a.record_path().exists());
}

/// A pi-acp without the steering patch. The install stays until the engine condemns it.
#[tokio::test]
async fn a_bridge_without_steering_is_unfit_and_can_be_condemned() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    a.installer
        .seed(install::packaged(RuntimeKind::Pi).unwrap());
    crate::runtime::browser::seed_server(&a.installer);
    place_executable(&FX.launch.program, &FX.launch.bare_program, &installed);
    a.installed().unwrap();
    let (result, group, _) = started(&a).await;
    let error = result.expect_err("the start fails");
    let unfit = error.downcast_ref::<UnfitInstall>().expect("typed");
    assert_eq!(unfit.why, Unfit::Lacks(Feature::Steering));
    assert!(!process::group_alive(group.0));
    a.installed().unwrap();
    a.condemn_install().await.unwrap();
    a.installed().unwrap_err();
}

#[tokio::test]
async fn a_hook_that_cannot_be_written_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    std::fs::write(a.layout.hooks_dir(), "").unwrap();
    let error = a
        .launch_from(&installed, &HookEndpoint::fixture(), &a.launch_now())
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains(&a.layout.hooks_dir().display().to_string()));
    assert!(
        a.start(LogSink::discard(), HookEndpoint::fixture())
            .await
            .is_err()
    );
    assert!(a.group.lock().unwrap().is_none());
}

#[test]
fn a_command_prefix_that_cannot_be_prepared_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    let dir = a.layout.runtime_dir(RuntimeKind::Pi);
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    // Nothing to read or remove there, so only writing the mark fails.
    std::os::unix::fs::symlink(tmp.path().join("missing"), &dir).unwrap();
    let hook = HookEndpoint::fixture();
    let error = (a.launch_from(&installed, &hook, &a.launch_now()).err()).unwrap();
    assert!(
        format!("{error:#}").contains("preparing EVY's command prefix"),
        "{error:#}"
    );
}

/// Puts bash where the launcher finds Node, so Pi's arguments are bash's.
fn seed_bash_for_pi(installed: &Installed) {
    let node = "#!/bin/sh\nshift\nexec /bin/bash \"$@\"\n";
    place_executable(&FX.launch.program, node, installed);
    place_executable(&FX.launch.pi_cli, "", installed);
}

/// Runs what pi-acp runs as Pi, as it does: with its own environment and arguments for Pi.
fn run_as_pi(launch: &Launch, args: &[&str], without: Option<&str>) -> std::process::Output {
    let spec = &launch.spec;
    let env = (spec.env.iter()).filter(|(name, _)| without.is_none_or(|w| name != w));
    std::process::Command::new(spec.env_value("PI_ACP_PI_COMMAND").unwrap())
        .args(args)
        .env_clear()
        .envs(env.map(|(k, v)| (k, v)))
        .current_dir(&spec.cwd)
        .output()
        .unwrap()
}

fn launched(a: &PiAdapter, installed: &Installed) -> Launch {
    a.launch_from(installed, &HookEndpoint::fixture(), &a.launch_now())
        .unwrap()
}

/// `~` in a file tool's path is Pi's `HOME`: what EVY judges it against must be the same folder.
#[test]
fn pi_runs_with_the_owners_home_which_is_the_one_file_paths_are_judged_against() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    seed_bash_for_pi(&installed);
    let launch = launched(&a, &installed);
    let script =
        "printf '%s\\n' \"$HOME\" \"$PATH\" \"$PI_CODING_AGENT_DIR\" \"$EVY_HOOK_TOKEN\" \"$1\"";
    let ran = run_as_pi(&launch, &["-c", script, "pi", "an argument"], None);
    assert!(ran.status.success(), "{ran:?}");
    let ran = String::from_utf8(ran.stdout).unwrap();
    let home = a.file_home().unwrap();
    assert_eq!(home, Path::new(&FX.launch.host_env["HOME"]));
    let path = environment::search_path().into_string().unwrap();
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        [
            home.to_str().unwrap(),
            &path,
            a.agent_dir().to_str().unwrap(),
            HookEndpoint::fixture().token(),
            "an argument",
        ]
    );
}

/// Without its own folder Pi would use the owner's `~/.pi`, and a part that is missing is an
/// error, never another `pi`.
#[test]
fn the_launcher_starts_nothing_without_pis_folder_or_a_part_of_the_install() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    seed_bash_for_pi(&installed);
    let launch = launched(&a, &installed);
    let refused = |without: Option<&str>, named: &str| {
        let ran = run_as_pi(&launch, &["-c", "echo ran"], without);
        assert!(!ran.status.success(), "{ran:?}");
        assert!(ran.stdout.is_empty(), "{ran:?}");
        let stderr = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert!(stderr.contains(named), "{stderr}");
    };
    for name in [
        "PI_CODING_AGENT_DIR",
        "EVY_PI_NODE",
        "EVY_PI_CLI",
        "EVY_OWNER_HOME",
        "EVY_OWNER_PATH",
    ] {
        refused(Some(name), name);
    }
    for part in [&FX.launch.pi_cli, &FX.launch.program] {
        let part = in_install(part, &installed);
        std::fs::remove_file(&part).unwrap();
        refused(None, part.to_str().unwrap());
    }
}

#[test]
fn an_owner_without_a_home_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    let host = install::HostEnvironment::from_vars([("PATH".into(), "/usr/bin".into())]);
    let config = config_in(tmp.path());
    let installer = Installer::new(config.layout().installs_dir(), &config.settings, host);
    let a = a.with_installer(installer);
    assert_eq!(a.file_home(), None);
    let hook = HookEndpoint::fixture();
    let error = (a.launch_from(&installed, &hook, &a.launch_now()).err()).unwrap();
    assert!(format!("{error:#}").contains("home folder"), "{error:#}");
}

#[test]
fn a_command_runs_as_the_owner_without_the_launchs_variables_and_with_the_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, installed) = launching(tmp.path());
    seed_bash_for_pi(&installed);
    let launch = launched(&a, &installed);
    let path = a.agent_dir().join(&PI_SESSION.layout.settings);
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let prefix = settings[native_tools::pi_command_setting()]
        .as_str()
        .unwrap();
    assert!(!prefix.ends_with('\n'));
    // As Pi does: its hook takes the credential out, and Pi puts its own folder on the path.
    let hook = HookEndpoint::fixture().env();
    let names: Vec<&str> = hook.iter().map(|(name, _)| name.as_str()).collect();
    let command = format!(
        "unset {}\nexport PATH=\"$PI_CODING_AGENT_DIR/bin:$PATH\" PI_SESSION_ID=1\n{prefix}\nprintenv",
        names.join(" ")
    );
    let ran = run_as_pi(&launch, &["-c", &command], None);
    assert!(ran.status.success(), "{ran:?}");
    let ran = String::from_utf8(ran.stdout).unwrap();
    let mark = a.command_marks();
    let value = std::fs::read_to_string(&mark.path).unwrap();
    for set in [
        format!("HOME={}", FX.launch.host_env["HOME"]),
        format!("PATH={}", environment::search_path().into_string().unwrap()),
        format!("{}={value}", mark.variable),
    ] {
        assert!(ran.lines().any(|line| line == set), "{set}: {ran}");
    }
    assert!(!ran.contains("PI_"), "{ran}");
    for name in LAUNCH.env.keys().filter(|name| *name != "HOME") {
        let set = format!("{name}=");
        assert!(!ran.lines().any(|line| line.starts_with(&set)), "{name}");
    }
}
