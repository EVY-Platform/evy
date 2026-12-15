//! Data dirs, runtime process cleanup and the shared fixtures of the tests that start the real
//! runtimes (`config/fixtures/host/{live,recall,live-adapters}.json`).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use evy_host::acp::TurnEvent;
use evy_host::api::{Command, LogLevel, LogLine, RuntimeState};
use evy_host::config::{DataLayout, Environment, HostConfig, Settings, host_id};
use evy_host::contracts::ACP;
use evy_host::engine::EngineHandle;
use evy_host::runtime::RuntimeKind;
use evy_host::store::Store;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::timing::TIMING;

/// Parses an embedded test fixture; only a broken fixture can fail.
pub fn fixture<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("fixture {name} is invalid: {e}"))
}

/// Fails a live test at once when a runtime asks for an approval the test does not expect,
/// instead of letting it run on against a refused tool. Says which request, in which session
/// and for what kind of tool; never what the request holds.
pub fn refuse_approval(event: &TurnEvent) {
    if let TurnEvent::PermissionRequested(request) = event {
        panic!(
            "a runtime asked for permission: request {} in {} ({})",
            request.key,
            request.session_id,
            request.kind_label()
        );
    }
}

/// The same for a test that drives the engine and sees only its log: the engine and the ACP
/// client warn, naming the method, about every permission request they refuse.
pub fn refuse_approval_log(line: &LogLine) {
    assert!(
        line.level < LogLevel::Warn || !line.message.contains(&ACP.methods.request_permission),
        "a runtime asked for permission: {line}"
    );
}

/// `config/fixtures/host/live.json`: what every live test binary shares.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    /// Name of the host data dir inside a test's temp dir.
    pub data_dir: String,
    /// Below `target/tmp`: the runtime installs every live test shares, so each runtime is
    /// downloaded and built once, not once per test.
    pub installs_dir: String,
    /// Below `target/tmp`: where the live suites write the classifier inputs they captured
    /// (`support::permission_capture`).
    pub permission_capture: String,
    pub pong: Pong,
    pub permission_parts: PermissionParts,
}

/// The environment variable that takes a part of the permission assessment away from a live
/// run, for the always-on plan's step 6: unset runs both parts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionParts {
    pub variable: String,
    /// The scripted local model refuses every request EVY makes of it (reading the owner's
    /// request, naming a page), as an Ollama without the model does.
    pub without_local_model: String,
    /// The host's classifier library folder is an empty folder in its data directory.
    pub without_classifier: String,
    /// That folder's name.
    pub empty_library: String,
}

/// Which parts of the permission assessment a live run has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parts {
    Both,
    WithoutLocalModel,
    WithoutClassifier,
}

/// The parts this run has, from [`PermissionParts::variable`]. An unknown value fails.
pub fn parts() -> Parts {
    let names = &LIVE.permission_parts;
    match std::env::var(&names.variable).ok() {
        None => Parts::Both,
        Some(value) if value == names.without_local_model => Parts::WithoutLocalModel,
        Some(value) if value == names.without_classifier => Parts::WithoutClassifier,
        Some(value) => panic!("{} has an unknown value {value:?}", names.variable),
    }
}

/// A liveness prompt and the word its reply must contain (case-insensitive).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pong {
    pub prompt: String,
    pub reply: String,
}

impl Pong {
    pub fn answered(&self, reply: &str) -> bool {
        reply.to_lowercase().contains(&self.reply)
    }
}

pub static LIVE: LazyLock<Live> = LazyLock::new(|| {
    fixture(
        "live.json",
        include_str!("../../../../config/fixtures/host/live.json"),
    )
});

/// `config/fixtures/host/recall.json`: a code planted in one turn and asked for in a later one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recall {
    pub code: String,
    pub plant: String,
    pub ask: String,
}

pub static RECALL: LazyLock<Recall> = LazyLock::new(|| {
    fixture(
        "recall.json",
        include_str!("../../../../config/fixtures/host/recall.json"),
    )
});

/// `config/fixtures/host/live-adapters.json`: shared by the live Pi and Hermes adapter tests.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapters {
    /// Host name of the adapter tests' config.
    pub host_name: String,
    /// Suffix of temp files a profile write must not leave behind.
    pub temp_suffix: String,
    /// Expected `agentInfo.name` per runtime.
    pub agents: AgentNames,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentNames {
    pub pi: String,
    pub hermes: String,
}

pub static ADAPTERS: LazyLock<Adapters> = LazyLock::new(|| {
    fixture(
        "live-adapters.json",
        include_str!("../../../../config/fixtures/host/live-adapters.json"),
    )
});

/// Live tests run on the real environment, like the app: `EVY_*` overrides apply.
pub fn live_settings() -> Settings {
    Settings::resolve(&Environment::from_process()).expect("the EVY_* environment is invalid")
}

/// A host config on [`live_settings`], with the shared runtime installs.
pub fn live_config(name: &str, path: &Path) -> HostConfig {
    shared_installs(HostConfig::new(name, path).with_settings(live_settings()))
}

/// `config` with the runtime installs every live test shares (never the owner's data folder),
/// and the classifier library `scripts/fetch-classifier.sh` put in the repository's `target`.
///
/// Run [`Parts::WithoutClassifier`], the library folder is an empty folder in the data directory
/// instead.
pub fn shared_installs(mut config: HostConfig) -> HostConfig {
    config.runtime_installs = Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join(&LIVE.installs_dir));
    config.classifier_library = Some(match parts() {
        Parts::WithoutClassifier => {
            let empty = config.data_dir.join(&LIVE.permission_parts.empty_library);
            std::fs::create_dir_all(&empty).expect("create the empty library folder");
            empty
        }
        _ => evy_host::engine::fetched_library_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        ),
    });
    config
}

/// A second connection to the engine's database, for assertions only.
pub fn inspect_store(config: &HostConfig) -> Store {
    Store::open(&config.layout().db(), &config.settings.engine().store)
        .expect("open the store for inspection")
}

/// A fresh data dir under `target/tmp` with its host key already created (so the test knows the
/// host ID before the engine starts).
pub struct Dir {
    _tmp: Option<tempfile::TempDir>,
    pub path: PathBuf,
    pub host_id: String,
}

impl Dir {
    pub fn new() -> Dir {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = tmp.path().join(&LIVE.data_dir);
        let host_id = host_id(&DataLayout::new(&path).load_or_create_secret_key().unwrap());
        Dir {
            _tmp: Some(tmp),
            path,
            host_id,
        }
    }
}

impl Drop for Dir {
    /// The staged gates are sealed read-only: open them so the temporary folder can be removed.
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let policies = DataLayout::new(&self.path).policies_dir();
        for entry in std::fs::read_dir(policies).into_iter().flatten().flatten() {
            let mode = evy_host::contracts::FILES.private_dir_mode;
            let _ = std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(mode));
        }
    }
}

/// Waits until `host` runs `kind`, ready, with no switch under way.
pub async fn wait_until_ready(host: &mut EngineHandle, kind: RuntimeKind) {
    tokio::time::timeout(
        TIMING.live(),
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == kind
                && snapshot.switch.is_none()
                && snapshot.runtime.state == RuntimeState::Ready
        }),
    )
    .await
    .expect("the runtime became ready")
    .unwrap();
}

/// Shuts `host`'s engine down gracefully, within the shutdown wait.
pub async fn shut_down(host: EngineHandle) {
    host.commands.send(Command::Shutdown).unwrap();
    tokio::time::timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
}

/// Ends every runtime process of the given hosts on drop (also on panic). Every process EVY
/// starts for a runtime works in that runtime's workspace, inside the host's data folder, so a
/// process whose working folder is inside one of these folders belongs to the test.
pub struct RuntimeGuard {
    roots: Vec<PathBuf>,
}

impl RuntimeGuard {
    pub fn new(dirs: &[&Dir]) -> RuntimeGuard {
        RuntimeGuard {
            roots: dirs.iter().map(|d| d.path.clone()).collect(),
        }
    }

    /// A guard over one data folder that is not a [`Dir`].
    pub fn over(path: &Path) -> RuntimeGuard {
        RuntimeGuard {
            roots: vec![path.to_path_buf()],
        }
    }

    /// (g) None of this test's runtime processes is left.
    pub async fn assert_none_left(&self) {
        // A stopped runtime's last children may still be exiting for a moment.
        let deadline = Instant::now() + TIMING.timeout();
        loop {
            let left = processes_under(&self.roots);
            if left.is_empty() {
                eprintln!("no runtime process left under {:?}", self.roots);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "runtime processes left: {left:?}"
            );
            tokio::time::sleep(TIMING.poll()).await;
        }
    }
}

impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        for (pid, _) in processes_under(&self.roots) {
            // The runtimes lead their own process groups: end the whole group.
            let group = unsafe { libc::getpgid(pid as libc::pid_t) };
            if group > 0 {
                evy_host::runtime::process::signal_group(group as u32, libc::SIGKILL);
            }
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}

/// Ends every process working inside `roots`: SIGTERM to each one's process group, up to
/// `grace` for them to exit, then SIGKILL to whatever is left.
pub async fn end_processes_under(roots: &[PathBuf], grace: std::time::Duration) {
    let signal = |signal: i32| {
        for (pid, _) in processes_under(roots) {
            let group = unsafe { libc::getpgid(pid as libc::pid_t) };
            if group > 0 {
                evy_host::runtime::process::signal_group(group as u32, signal);
            }
            unsafe { libc::kill(pid as libc::pid_t, signal) };
        }
    };
    signal(libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while !processes_under(roots).is_empty() && Instant::now() < deadline {
        tokio::time::sleep(TIMING.poll()).await;
    }
    signal(libc::SIGKILL);
}

/// `(pid, command line)` of every process of this user whose working folder is inside one of
/// `roots`.
pub fn processes_under(roots: &[PathBuf]) -> Vec<(u32, String)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    // The working folders the system reports are canonical (`/private/var/…` on macOS).
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let Ok(mut system) = System::new() else {
        return Vec::new();
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let own = std::process::id();
    system
        .processes()
        .iter()
        .filter(|(pid, _)| pid.as_u32() != own)
        .filter_map(|(pid, process)| {
            let cwd = process.cwd()?;
            roots.iter().any(|root| cwd.starts_with(root)).then(|| {
                let cmd: Vec<String> = process
                    .cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                (pid.as_u32(), cmd.join(" "))
            })
        })
        .collect()
}
