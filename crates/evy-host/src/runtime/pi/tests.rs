use std::sync::LazyLock;

use evy_contracts::fill;
use evy_contracts::runtime_names::{Feature, Features, ToolGroup};
use evy_test_support::environment;
use serde::Deserialize;

use super::*;
use crate::acp::{Unfit, UnfitInstall};
use crate::disk::block_atomic_write;
use crate::process_group::group_alive;
use crate::runtime::ProgramsChanged;
use crate::runtime::browser::idle_target;
use crate::runtime::fake_home::{self, HOME};
use crate::runtime::process::ProcessRecord;
use crate::runtime::tests::{assert_refuses_a_linked_folder, started};
use evy_contracts::installs::Source;
use serde_json::json;

mod profile;

impl PiAdapter {
    fn launch_now(&self) -> LaunchGroups {
        self.native.now()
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
    mine: Mine,
    model_override: ModelOverride,
    import: Import,
    native: Native,
    session_ids: SessionIds,
    launch: LaunchCase,
}

/// The launch of the programs in a fake home; the paths are below the data folder.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchCase {
    /// In place of pi-acp: leaves a process running in its group, and exits on the first
    /// ACP request, having copied its record to `recorded` in the workspace.
    fake_program: String,
    /// In place of pi-acp: answers `initialize` as a pi-acp without steering, then waits.
    bare_program: String,
    /// In place of pi-acp or Pi: says which Node.js a `node` on its `PATH` is.
    node_teller: String,
    /// In place of Pi: what matters of the launcher its installer writes.
    managed_launcher: String,
    /// In place of Pi: bash, so Pi's arguments are bash's.
    bash: String,
    home: String,
    agent: String,
    workspace: String,
    env: BTreeMap<String, String>,
    host_env: BTreeMap<String, String>,
    absent: Vec<String>,
    passed: Vec<String>,
    not_installed: String,
}

/// A model of the owner's own, in the profile.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mine {
    address: String,
    model: String,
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
    builtin_mcp: String,
    system: String,
    settings: String,
    models: String,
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
    let mut config = HostConfig::new(&FX.host.name, root, idle_target(root));
    config.install_home = Some(fake_home::home_of(root));
    config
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
    // Nothing was looked for yet.
    assert_eq!((d.install.as_str(), d.command.as_str()), ("", ""));
    assert!(d.versions.is_empty());
    assert_eq!(a.kind(), RuntimeKind::Pi);
    assert_eq!(
        adapter().import_path(&FX.import_path.session_id),
        Path::new(&FX.import_path.path)
    );
}

/// The fixture's environment of the host process.
fn owner() -> HostEnvironment {
    let vars = FX.launch.host_env.iter();
    let vars = vars.map(|(k, v)| (k.into(), v.into()));
    HostEnvironment::from_vars(vars.chain([("PATH".into(), environment::search_path())]))
}

/// An adapter below `root` whose host process has the fixture's environment, and the programs it
/// would find in its home, which is empty.
fn launching(root: &Path) -> (PiAdapter, Programs) {
    let a = PiAdapter::for_owner(&config_in(root), owner());
    (a, fake_home::programs(&fake_home::home_of(root)))
}

/// `launching`, with every program in its home and `adapter` in the place of pi-acp.
fn launching_fake(root: &Path, adapter: &str) -> PiAdapter {
    let (a, _) = launching(root);
    fake_home::put_pi(a.programs.home(), adapter);
    fake_home::put_browser_server(a.programs.home());
    a.mcp_adapter().pretend_installed();
    a
}

#[test]
fn the_launch_runs_the_pi_found_with_evys_profile_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.launch;
    let (a, programs) = launching(tmp.path());
    let Launch { spec, .. } = a
        .launch_from(&programs, &HookEndpoint::fixture().into(), &a.launch_now())
        .unwrap();
    let at = |place: &str| a.programs.home().join(place);
    assert_eq!(spec.program, at(&HOME.pi_acp));
    assert!(spec.args.is_empty());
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
    assert_eq!(
        value("EVY_PI_PROGRAM").map(PathBuf::from),
        Some(at(&HOME.pi))
    );
    let mark = a.command_marks();
    assert_eq!(
        value(&mark.variable),
        std::fs::read_to_string(&mark.path).ok()
    );
    let servers = std::fs::read(a.agent_dir().join(&PI_SESSION.layout.mcp)).unwrap();
    let direct = profiles::direct_tools(&serde_json::from_slice(&servers).unwrap());
    assert!(!direct.is_empty());
    assert_eq!(value("MCP_DIRECT_TOOLS"), Some(direct));
    for (name, want) in &l.env {
        assert_eq!(value(name).as_deref(), Some(want.as_str()), "{name}");
    }
    for name in &l.absent {
        assert_eq!(value(name), None, "{name}");
    }
    for name in &l.passed {
        assert_eq!(value(name), l.host_env.get(name).cloned(), "{name}");
    }
}

/// Another Node.js on the owner's `PATH` may be too old for them.
#[test]
fn pi_and_its_adapter_get_the_node_found() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.node_teller);
    let home = a.programs.home();
    fake_home::put(home, &HOME.pi, &FX.launch.node_teller);
    let launch = launched(&a, &fake_home::programs(home));
    let adapter = std::process::Command::new(&launch.spec.program)
        .env_clear()
        .envs(launch.spec.env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    for ran in [adapter, run_as_pi(&launch, &[], None)] {
        let node = String::from_utf8(ran.stdout).unwrap();
        assert_eq!(Path::new(node.trim()), home.join(&HOME.node));
    }
}

/// Pi's own launcher prefers the Node.js its installer once put in the owner's home. That one is not
/// what EVY found and checked, and nothing Pi runs may see how EVY keeps it out.
#[test]
fn pis_own_launcher_runs_it_on_the_node_found_and_not_on_an_older_one() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("owner/.local/share/pi-node/current/bin");
    fake_home::put(&old, "node", "#!/bin/sh\necho the old one\n");
    let path = environment::search_path();
    let host = HostEnvironment::from_vars([
        ("HOME".into(), tmp.path().join("owner").into_os_string()),
        ("PATH".into(), path.clone()),
    ]);
    let a = PiAdapter::for_owner(&config_in(tmp.path()), host);
    let home = a.programs.home();
    fake_home::put(home, &HOME.pi, &FX.launch.managed_launcher);
    let node = fake_home::put(home, &HOME.node, &FX.launch.bash);
    let launch = launched(&a, &fake_home::programs(home));
    let ran = run_as_pi(&launch, &["-c", "echo \"$PATH\"; printenv"], None);
    assert!(ran.status.success(), "{ran:?}");
    let ran = String::from_utf8(ran.stdout).unwrap();
    let node = node.parent().unwrap().display();
    let path = format!("{node}:{}", path.to_str().unwrap());
    assert_eq!(ran.lines().next(), Some(path.as_str()));
    assert!(
        !ran.contains("XDG_DATA_HOME") && !ran.contains("EVY_PI"),
        "{ran}"
    );
}

/// Its npm fails, so an install would too.
#[tokio::test]
async fn a_copy_i_installed_myself_is_run_as_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    let home = a.programs.home();
    a.prepare(&ProgressSink::discard()).await.unwrap();
    let programs = a.programs();
    assert!(programs.iter().all(|found| found.source == Source::Found));
    fake_home::assert_programs_of(RuntimeKind::Pi, &programs);
    let d = a.describe();
    assert_eq!(Path::new(&d.install), home.join(&HOME.pi_acp));
    assert_eq!(d.command, d.install);
    for tool in ["node", "pi", "pi-acp"] {
        assert_eq!(d.versions[tool], HOME.versions[tool]);
    }
    let text = std::fs::read_to_string(home.join(&HOME.pi_acp)).unwrap();
    assert_eq!(text, FX.launch.bare_program);
}

#[tokio::test]
async fn a_start_with_no_pi_found_runs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, _) = launching(tmp.path());
    let error = a
        .start(LogSink::discard(), HookEndpoint::fixture().into())
        .await
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains(&FX.launch.not_installed),
        "{error:#}"
    );
    assert!(a.group.lock().unwrap().is_none());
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
    let error = a.import_history(&o.session_id, &[]).await.unwrap_err();
    assert_eq!(error.to_string(), "no launch has read Pi's profile");
    a.write_config(&a.launch_now(), None, None).unwrap();
    a.import_history(&o.session_id, &[]).await.unwrap();
    let text = std::fs::read_to_string(a.import_path(&o.session_id)).unwrap();
    let change: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(change["modelId"], format!("evy-{}", o.model));
    let evys = profiles::binding(RuntimeKind::Pi, &a.model());
    assert_eq!(change["provider"], evys.provider.as_str());
}

#[tokio::test]
async fn import_writes_a_new_file_only() {
    let tmp = tempfile::tempdir().unwrap();
    let i = &FX.import;
    let a = adapter_in(tmp.path());
    a.write_config(&a.launch_now(), None, None).unwrap();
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
    a.write_config(&a.launch_now(), None, None).unwrap();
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

fn with_groups(root: &Path, groups: &[ToolGroup]) -> PiAdapter {
    let settings = crate::config::Settings::defaults()
        .with_native_tools(RuntimeKind::Pi, groups)
        .unwrap();
    PiAdapter::for_owner(&config_in(root).with_settings(settings), owner())
}

/// Every launch gives pi-acp this launch's address and token; the enabled groups' built-in
/// tools are Pi's default tools.
#[test]
fn every_launch_passes_this_launchs_address_and_token() {
    let tmp = tempfile::tempdir().unwrap();
    let (plain, programs) = launching(tmp.path());
    let read = |file: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(plain.agent_dir().join(file)).unwrap())
            .unwrap()
    };
    let hook = HookEndpoint::fixture();
    let all = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];
    for groups in [&all[..], &[ToolGroup::Browser]] {
        let a = with_groups(tmp.path(), groups);
        let Launch { spec, .. } = a
            .launch_from(&programs, &hook.clone().into(), &a.launch_now())
            .unwrap();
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

/// Also with a server that an earlier launch left in the profile.
#[tokio::test]
async fn a_start_without_the_browser_server_has_no_browser_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    let home = a.programs.home();
    let mut names = Vec::new();
    for there in [true, false] {
        if !there {
            std::fs::remove_file(home.join(&HOME.chrome_server)).unwrap();
        }
        let (result, _group, _) = started(&a).await;
        assert_eq!(result.unwrap().browser.server().is_some(), there);
        let mcp = std::fs::read(a.agent_dir().join(&PI_SESSION.layout.mcp)).unwrap();
        let mcp: Value = serde_json::from_slice(&mcp).unwrap();
        names.push(mcp["mcpServers"].as_object().unwrap().len());
        a.stop().await.unwrap();
    }
    assert_eq!(names[0], names[1] + 1);
}

/// Without its record a crashed host's pi-acp could not be ended, so the start fails and
/// ends it.
#[tokio::test]
async fn a_pi_that_cannot_be_recorded_fails_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.fake_program);
    block_atomic_write(&a.record_path());
    let (result, group, _) = started(&a).await;
    let error = format!("{:#}", result.expect_err("the start fails"));
    assert!(error.contains("recording pi-acp"), "{error}");
    assert!(!group_alive(group.0));
    assert!(a.group.lock().unwrap().is_none());
    assert!(!a.record_path().exists());
}

/// pi-acp is on record before it is asked anything, and a failed handshake ends all of its
/// group, not only pi-acp.
#[tokio::test]
async fn a_failed_handshake_leaves_nothing_running() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.fake_program);
    let (result, group, _) = started(&a).await;
    let error = format!("{:#}", result.expect_err("the start fails"));
    assert!(error.contains("starting Pi"), "{error}");
    let recorded = ProcessRecord::read(&a.workspace().join("recorded")).unwrap();
    assert_eq!(recorded.pid, group.0);
    assert!(!group_alive(group.0));
    assert!(a.group.lock().unwrap().is_none());
    assert!(!a.record_path().exists());
}

/// The agent says that it has no steering, but its version has it.
#[tokio::test]
async fn a_start_uses_what_the_version_of_pi_acp_has() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    assert_eq!(a.describe().features, Features::default());
    let (result, _group, _) = started(&a).await;
    let info = result.unwrap().info;
    assert!(!info.advertised.contains(&Feature::Steering));
    let all: Features = Feature::ALL.into_iter().collect();
    assert_eq!(a.describe().features, all);
    a.stop().await.unwrap();
}

/// Its site cannot be reached here, so the install of the adapter fails.
#[tokio::test]
async fn a_preparation_that_failed_describes_what_is_there_without_the_adapter() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    std::fs::remove_file(a.programs.home().join(&HOME.pi_acp)).unwrap();
    let failed = a.prepare(&ProgressSink::discard()).await;
    assert!(failed.is_err());
    let d = a.describe();
    assert_eq!((d.install.as_str(), d.command.as_str()), ("", ""));
    let versions: Vec<_> = d.versions.iter().map(|(k, v)| (k.as_str(), v)).collect();
    assert_eq!(
        versions,
        [
            ("node", &HOME.versions["node"]),
            ("pi", &HOME.versions["pi"])
        ]
    );
}

/// Nothing is started. It stays until the engine condemns it, which leaves Pi and Node.js.
#[tokio::test]
async fn a_pi_acp_too_old_to_load_sessions_is_unfit_and_can_be_condemned() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    fake_home::put_pi_acp_version(a.programs.home(), "0.0.8");
    fake_home::installed_by_evy(&config_in(tmp.path()), PI_ACP, "0.0.8");
    let there = |place: &str| a.programs.home().join(place).exists();
    let prepared = a.prepare(&ProgressSink::discard()).await.unwrap_err();
    let start = a
        .start(LogSink::discard(), HookEndpoint::fixture().into())
        .await;
    for error in [prepared, start.unwrap_err()] {
        let unfit = error.downcast_ref::<UnfitInstall>().expect("typed");
        assert!(matches!(unfit.why, Unfit::TooOld(_)), "{unfit}");
    }
    assert!(a.group.lock().unwrap().is_none());
    assert_eq!(a.describe().features, Features::default());
    assert!(there(&HOME.pi_acp));
    a.condemn_install().await.unwrap();
    assert!(!there(&HOME.pi_acp));
    assert!(there(&HOME.pi) && there(&HOME.node));
}

/// A restart prepares nothing, and the owner may have replaced the adapter meanwhile.
#[tokio::test]
async fn a_restart_on_another_program_than_was_prepared_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    a.prepare(&ProgressSink::discard()).await.unwrap();
    for _ in 0..2 {
        a.programs.for_start().await.unwrap();
    }
    fake_home::put_pi_acp_version(a.programs.home(), "0.0.8");
    let changed = a.programs.for_start().await.unwrap_err();
    assert!(changed.is::<ProgramsChanged>(), "{changed:#}");

    // One that is gone is installed again, by preparing.
    std::fs::remove_file(a.programs.home().join(&HOME.pi_acp)).unwrap();
    let gone = a.programs.for_start().await.unwrap_err();
    assert!(gone.is::<ProgramsChanged>(), "{gone:#}");
    assert!(
        format!("{gone:#}").contains("not installed yet"),
        "{gone:#}"
    );
}

#[tokio::test]
async fn a_hook_that_cannot_be_written_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching(tmp.path());
    std::fs::write(a.layout.hooks_dir(), "").unwrap();
    let error = a
        .launch_from(&programs, &HookEndpoint::fixture().into(), &a.launch_now())
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains(&a.layout.hooks_dir().display().to_string()));
    assert!(
        a.start(LogSink::discard(), HookEndpoint::fixture().into())
            .await
            .is_err()
    );
    assert!(a.group.lock().unwrap().is_none());
}

#[test]
fn a_command_prefix_that_cannot_be_prepared_fails_the_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching(tmp.path());
    let dir = a.layout.runtime_dir(RuntimeKind::Pi);
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    // Nothing to read or remove there, so only writing the mark fails.
    std::os::unix::fs::symlink(tmp.path().join("missing"), &dir).unwrap();
    let hook = HookEndpoint::fixture();
    let error = (a
        .launch_from(&programs, &hook.into(), &a.launch_now())
        .err())
    .unwrap();
    assert!(
        format!("{error:#}").contains("preparing EVY's command prefix"),
        "{error:#}"
    );
}

/// `launching_fake`, with bash in the place of Pi.
fn launching_bash(root: &Path) -> (PiAdapter, Programs) {
    let a = launching_fake(root, &FX.launch.bare_program);
    fake_home::put(a.programs.home(), &HOME.pi, &FX.launch.bash);
    let programs = fake_home::programs(a.programs.home());
    (a, programs)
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

fn launched(a: &PiAdapter, programs: &Programs) -> Launch {
    a.launch_from(programs, &HookEndpoint::fixture().into(), &a.launch_now())
        .unwrap()
}

/// `~` in a file tool's path is Pi's `HOME`: what EVY judges it against must be the same folder.
#[test]
fn pi_runs_with_the_owners_home_which_is_the_one_file_paths_are_judged_against() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching_bash(tmp.path());
    let launch = launched(&a, &programs);
    let script =
        "printf '%s\\n' \"$HOME\" \"$PATH\" \"$PI_CODING_AGENT_DIR\" \"$EVY_HOOK_TOKEN\" \"$1\"";
    let ran = run_as_pi(&launch, &["-c", script, "pi", "an argument"], None);
    assert!(ran.status.success(), "{ran:?}");
    let ran = String::from_utf8(ran.stdout).unwrap();
    let home = a.file_home().unwrap();
    assert_eq!(home, Path::new(&FX.launch.host_env["HOME"]));
    let node = a.programs.home().join(&HOME.node);
    let node = node.parent().unwrap().display();
    let path = environment::search_path().into_string().unwrap();
    let path = format!("{node}:{path}");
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

/// A server whose first start failed has another chance in the next session, and what the adapter
/// learned of the others stays. The model never gets the adapter's own `mcp` tool.
#[test]
fn the_launcher_has_the_adapter_try_a_failed_server_again_and_hides_its_own_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching_bash(tmp.path());
    let launch = launched(&a, &programs);
    let learned = a.agent_dir().join("mcp-cache.json");
    let failed = json!({"servers": {"a": {"tools": []}, "b": {"discoveryFailed": true}}});
    for (cache, stays) in [(json!({"servers": {"a": {}}}), true), (failed, false)] {
        std::fs::write(&learned, cache.to_string()).unwrap();
        let ran = run_as_pi(&launch, &["-c", "printf '%s ' \"$@\"", "pi", "mine"], None);
        assert_eq!(
            String::from_utf8_lossy(&ran.stdout),
            "mine --exclude-tools mcp "
        );
        assert_eq!(learned.exists(), stays);
    }
}

/// Without its own folder Pi would use the owner's `~/.pi`, and a part that is missing is an
/// error, never another `pi`.
#[test]
fn the_launcher_starts_nothing_without_pis_folder_pi_or_its_node() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching_bash(tmp.path());
    let launch = launched(&a, &programs);
    let refused = |without: Option<&str>, named: &str| {
        let ran = run_as_pi(&launch, &["-c", "echo ran"], without);
        assert!(!ran.status.success(), "{ran:?}");
        assert!(ran.stdout.is_empty(), "{ran:?}");
        let stderr = String::from_utf8_lossy(&ran.stderr).into_owned();
        assert!(stderr.contains(named), "{stderr}");
    };
    for name in [
        "PI_CODING_AGENT_DIR",
        "EVY_PI_PROGRAM",
        "EVY_PI_NODE_BIN",
        "EVY_OWNER_HOME",
        "EVY_OWNER_PATH",
    ] {
        refused(Some(name), name);
    }
    for part in [&HOME.node, &HOME.pi] {
        let part = a.programs.home().join(part);
        std::fs::remove_file(&part).unwrap();
        refused(None, part.to_str().unwrap());
    }
}

#[test]
fn an_owner_without_a_home_starts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let host = HostEnvironment::from_vars([("PATH".into(), "/usr/bin".into())]);
    let a = PiAdapter::for_owner(&config_in(tmp.path()), host);
    let programs = fake_home::programs(a.programs.home());
    assert_eq!(a.file_home(), None);
    let hook = HookEndpoint::fixture();
    let error = (a
        .launch_from(&programs, &hook.into(), &a.launch_now())
        .err())
    .unwrap();
    assert!(format!("{error:#}").contains("home folder"), "{error:#}");
}

#[test]
fn a_command_runs_as_the_owner_without_the_launchs_variables_and_with_the_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, programs) = launching_bash(tmp.path());
    let launch = launched(&a, &programs);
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
