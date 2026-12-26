//! The site every tool is installed from here, and the computer it is installed on.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse as _, Redirect, Response};
use evy_contracts::os::{Os, PerOs};
use rustix::process::Pid;
use serde::Deserialize;
use serde_json::Value;

use super::*;
use crate::config::timing::millis;
use crate::config::{Environment, Settings};
use crate::deps::DEPENDENCIES_JSON;
use crate::deps::InstallHolds;
use crate::deps::download::Transport;
use crate::deps::manager::ToolManager;
use crate::deps::system::{SystemSpec, SystemTool};
use crate::digest::sha256_hex;
use crate::disk::write_atomic_executable;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    /// The official sites, for which the local server stands.
    sites: Vec<String>,
    /// By path: what is served as JSON.
    published: BTreeMap<String, Value>,
    /// By path: the path it leads to.
    redirects: BTreeMap<String, String>,
    index: Value,
    /// The newest long-term release in `index`.
    pub(super) newest: String,
    pub(super) node_folder: String,
    /// The files of its archive.
    pub(super) node: BTreeMap<String, Vec<String>>,
    pi_installer: Vec<String>,
    hermes_installer: Vec<String>,
    /// An installer that says its steps as Hermes' own does.
    pub(super) hermes_fails: Vec<String>,
    /// A Pi of the version in the file its installer writes.
    pub(super) managed_pi: String,
    /// Installs `{version}`. Like the official one, it takes the command of a Pi from npm away.
    pub(super) pi_updater: Vec<String>,
    /// Leaves a Hermes that runs `{runs}`.
    pub(super) hermes_updater: Vec<String>,
    /// Where Homebrew installs itself.
    homebrew: PerOs<String>,
    /// The Homebrew in `{prefix}`, whose new Node.js runs `{runs}`.
    pub(super) brew: Vec<String>,
    /// Writes its process id, and ends once a line is written to `go`.
    pub(super) waiting_installer: Vec<String>,
    /// Longer than it takes to write its process id, however busy the machine.
    #[serde(rename = "step_limit_ms", deserialize_with = "millis")]
    pub(super) step_limit: Duration,
    #[serde(rename = "check_settle_ms", deserialize_with = "millis")]
    pub(super) check_settle: Duration,
    pub(super) npm_flags: String,
    pub(super) hermes_flags: String,
    git: String,
    owner: BTreeMap<String, String>,
    /// The variables of the owner's that an installer gets.
    pub(super) passed: Vec<String>,
    /// The variables a shell sets itself.
    pub(super) shell_adds: Vec<String>,
    system_path: String,
}

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../../config/fixtures/host/official_tools.json"
    ))
    .unwrap()
});

pub(super) fn lines(script: &[String]) -> String {
    script.join("\n") + "\n"
}

/// The packaged spec of `tool`.
fn packaged(tool: &str) -> Value {
    let path = format!("config/install/{tool}.json");
    serde_json::from_str(crate::deps::packaged(tool, &path).unwrap()).unwrap()
}

pub(super) struct Site {
    /// By path. Its first part is the place of the site in `sites`.
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    redirects: Mutex<BTreeMap<String, String>>,
    asked: Mutex<Vec<String>>,
    /// Serves nothing any more.
    pub(super) gone: AtomicBool,
    pub(super) archive_name: String,
}

async fn answer(State(site): State<Arc<Site>>, uri: Uri) -> Response {
    let path = uri.path().to_owned();
    site.asked.lock().unwrap().push(path.clone());
    if let Some(to) = site.redirects.lock().unwrap().get(&path) {
        return Redirect::to(to).into_response();
    }
    let file = site.files.lock().unwrap().get(&path).cloned();
    match file {
        Some(file) if !site.gone.load(Ordering::SeqCst) => file.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

impl Site {
    /// The paths asked for.
    pub(super) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// Has the address `path` lead to `to`.
    pub(super) fn redirect(&self, path: &str, to: &str) {
        (self.redirects.lock().unwrap()).insert(path.to_owned(), to.to_owned());
    }

    /// Serves `content` at `path`, which leads nowhere else.
    pub(super) fn serve(&self, path: &str, content: impl Into<Vec<u8>>) {
        self.redirects.lock().unwrap().remove(path);
        (self.files.lock().unwrap()).insert(path.to_owned(), content.into());
    }

    /// Serves `content` in the place of every file named `name`.
    pub(super) fn replace(&self, name: &str, content: impl Into<Vec<u8>>) {
        let content = content.into();
        let mut files = self.files.lock().unwrap();
        for (path, file) in files.iter_mut() {
            if path.ends_with(name) {
                file.clone_from(&content);
            }
        }
    }
}

/// The release's archive: its files below one folder named like it, as nodejs.org packs them.
fn archive(name: &str) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    for (path, script) in &FX.node {
        let file = folder.path().join(name).join(path);
        write_atomic_executable(&file, lines(script).as_bytes()).unwrap();
    }
    let packed = std::process::Command::new("tar")
        .args(["-czf", "-", "-C"])
        .arg(folder.path())
        .arg(name)
        .output()
        .unwrap();
    assert!(packed.status.success());
    packed.stdout
}

/// A folder that stands for this computer, and a host on it.
pub(super) struct Computer {
    folder: tempfile::TempDir,
    os: Os,
    pub(super) site: Arc<Site>,
    /// The address of `site`.
    server: String,
    registry: Registry,
    pub(super) config: HostConfig,
    variables: Environment,
}

impl Computer {
    pub(super) async fn new() -> Computer {
        let os = Os::current().unwrap();
        let step = &packaged("node")["systems"][os.as_str()]["steps"][0]["do"]["latest"];
        let platform_name = step["platforms"][std::env::consts::ARCH].as_str().unwrap();
        let release = format!("node-v{}-{platform_name}", FX.newest);
        let archive_name = format!("{release}.tar.gz");
        let packed = archive(&release);
        let sums = format!(
            "{}  other\n{}  {archive_name}\n",
            "1".repeat(64),
            sha256_hex(&packed)
        );
        let dist = format!("/0/dist/v{}", FX.newest);
        let mut files: BTreeMap<String, Vec<u8>> = [
            ("/0/dist/index.json".to_owned(), FX.index.to_string().into()),
            (format!("{dist}/{archive_name}"), packed),
            (format!("{dist}/SHASUMS256.txt"), sums.into()),
            ("/1/install.sh".to_owned(), lines(&FX.pi_installer).into()),
            (
                "/2/install.sh".to_owned(),
                lines(&FX.hermes_installer).into(),
            ),
        ]
        .into();
        for (path, answer) in &FX.published {
            files.insert(path.clone(), answer.to_string().into());
        }
        let site = Arc::new(Site {
            files: Mutex::new(files),
            redirects: Mutex::default(),
            asked: Mutex::default(),
            gone: AtomicBool::new(false),
            archive_name,
        });
        let loopback = Settings::defaults().host().tool_bind().ip();
        let listener = tokio::net::TcpListener::bind((loopback, 0)).await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        for (path, to) in &FX.redirects {
            site.redirect(path, &format!("{server}{to}"));
        }
        let app = Router::new().fallback(answer).with_state(site.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("data");
        let browser = crate::runtime::browser::idle_target(&data);
        let mut config = HostConfig::new("host", &data, browser);
        config.install_home = Some(folder.path().to_owned());
        let computer = Computer {
            folder,
            os,
            site,
            registry: local_registry(&server),
            server,
            config,
            variables: Environment::empty(),
        };
        computer.put("bin/git", FX.git.trim_start_matches("#!/bin/sh\n"));
        computer
    }

    pub(super) fn path(&self, below: &str) -> PathBuf {
        self.folder.path().join(below)
    }

    /// The folder of this computer's Homebrew, below its root.
    pub(super) fn homebrew(&self) -> &'static str {
        FX.homebrew.get(self.os)
    }

    /// The program `path`, which runs `script`.
    pub(super) fn put(&self, path: &str, script: &str) -> PathBuf {
        let file = self.path(path);
        write_atomic_executable(&file, format!("#!/bin/sh\n{script}\n").as_bytes()).unwrap();
        file
    }

    /// A Node.js of `version`, with an npm that does nothing, where its makers' archive would be
    /// linked.
    pub(super) fn put_node(&self, version: &str) -> PathBuf {
        self.put(&format!("{}/npm", FX.node_folder), "");
        self.put(
            &format!("{}/node", FX.node_folder),
            &format!("echo v{version}"),
        )
    }

    pub(super) fn make_fifo(&self, name: &str) {
        let made = std::process::Command::new("mkfifo")
            .arg(self.path(name))
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// The process of the installer that waits.
    pub(super) async fn installer(&self) -> Pid {
        let file = self.path("pid");
        waits::until_some("the installer runs", TIMING.timeout(), || {
            let pid = std::fs::read_to_string(&file).ok()?;
            Pid::from_raw(pid.trim().parse().unwrap())
        })
        .await
    }

    /// The commands that ran, each with its arguments.
    pub(super) fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.path("calls")).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    pub(super) fn remove(&self, path: &str) {
        std::fs::remove_file(self.path(path)).unwrap();
    }

    /// The most that `tool`'s installer may hold.
    pub(super) fn installer_limit(&self, tool: &str) -> usize {
        let steps = &packaged(tool)["systems"][self.os.as_str()]["steps"];
        let limit = (steps.as_array().unwrap().iter())
            .find_map(|step| step["do"]["download"]["max_bytes"].as_u64());
        usize::try_from(limit.unwrap()).unwrap()
    }

    /// Resolves the host's settings again, with `variable` set.
    pub(super) fn set(&mut self, variable: &str, value: &Path) {
        self.variables = self.variables.clone().with(variable, value);
        self.config.settings = Arc::new(Settings::resolve(&self.variables).unwrap());
    }

    pub(super) fn limit_steps(&mut self, limit: Duration) {
        let settings = Settings::defaults_with(|o| o.timing.install.step_timeout = limit);
        self.config.settings = Arc::new(settings.unwrap());
    }

    pub(super) fn limit_checks(&mut self, settle: Duration) {
        let settings = Settings::defaults_with(|o| o.timing.install.check_settle = settle);
        self.config.settings = Arc::new(settings.unwrap());
    }

    /// Has `tool`, of which EVY can use one version alone, be the file `content`. Returns where the site
    /// has it for this computer, and its name.
    pub(super) fn pin(&mut self, tool: &str, content: &str) -> (String, String) {
        let text = local_spec(tool, &self.server);
        let mut spec: Value = serde_json::from_str(&text).unwrap();
        for build in spec["builds"].as_array_mut().unwrap() {
            build["sha256"] = sha256_hex(content.as_bytes()).into();
        }
        let mut pinned = SystemSpec::parse(&spec.to_string()).unwrap();
        pinned.transport = Transport::Plain;
        let build = pinned.build(self.os).unwrap().unwrap();
        let address = build.source.strip_prefix(&self.server).unwrap().to_owned();
        let file = build.file.clone();
        self.registry.tools.get_mut(tool).unwrap().spec = Arc::new(pinned);
        (address, file)
    }

    /// `tool` alone, as its provider.
    pub(super) fn tool(&self, tool: &str) -> SystemTool {
        self.tool_of(tool, &self.config)
    }

    /// `tool` alone, for the host `config` is for.
    pub(super) fn tool_of(&self, tool: &str, config: &HostConfig) -> SystemTool {
        let path = format!("{}:{}", self.path("bin").display(), FX.system_path);
        (self.registry)
            .system_tool(tool, config, &self.owner(&path), Vec::new())
            .unwrap()
    }

    /// Every tool of this computer, whose model server is elsewhere.
    pub(super) fn manager(&self) -> ToolManager {
        self.manager_of(&self.config)
    }

    /// [`Self::manager`] of the host `config` is for.
    pub(super) fn manager_of(&self, config: &HostConfig) -> ToolManager {
        let path = format!("{}:{}", self.path("bin").display(), FX.system_path);
        ToolManager::for_host(&self.registry, config, &self.owner(&path), None).unwrap()
    }

    /// Another host of the same owner.
    pub(super) fn other_host(&self) -> HostConfig {
        let mut other = self.config.clone();
        other.data_dir = self.path("other-data");
        other
    }

    /// Where every host keeps the version of `tool` before an update.
    pub(super) fn kept(&self, tool: &str) -> PathBuf {
        let kept = crate::deps::shared(&self.registry.kept, &self.config, &self.owner(""));
        kept.unwrap().join(tool)
    }

    pub(super) fn toolset(&self, tool: &str) -> Toolset {
        self.toolset_of(tool, &self.config)
    }

    /// `tool` for the host `config` is for.
    pub(super) fn toolset_of(&self, tool: &str, config: &HostConfig) -> Toolset {
        let path = format!("{}:{}", self.path("bin").display(), FX.system_path);
        Toolset::for_host(
            &self.registry,
            tool,
            config,
            &self.owner(&path),
            &InstallHolds::default(),
        )
        .unwrap()
    }

    /// `tool` for an owner whose `PATH` is `folder` alone.
    pub(super) fn toolset_on(&self, tool: &str, folder: &Path) -> Toolset {
        let owner = self.owner(folder.to_str().unwrap());
        Toolset::for_host(
            &self.registry,
            tool,
            &self.config,
            &owner,
            &InstallHolds::default(),
        )
        .unwrap()
    }

    /// The owner's environment. Its home is another folder than the computer's own.
    fn owner(&self, path: &str) -> HostEnvironment {
        let own = FX.owner.iter().map(|(k, v)| (k.into(), v.into()));
        let home = self.path("owner").into_os_string();
        let place = [("PATH".into(), path.into()), ("HOME".into(), home)];
        HostEnvironment::from_vars(own.chain(place))
    }

    pub(super) async fn ensure(&self, tool: &str) -> Result<Programs, FailedEnsure> {
        (self.toolset(tool)).ensure(&ProgressSink::discard()).await
    }
}

/// The packaged spec of `tool`, whose sites are at `server`.
fn local_spec(tool: &str, server: &str) -> String {
    let mut text = packaged(tool).to_string();
    for (index, site) in FX.sites.iter().enumerate() {
        text = text.replace(site, &format!("{server}/{index}"));
    }
    assert!(
        !text.contains("https://"),
        "a test may not leave this machine"
    );
    text
}

/// The packaged registry, whose official installs come from `server`.
fn local_registry(server: &str) -> Registry {
    let mut registry = Registry::new(DEPENDENCIES_JSON).unwrap();
    for (name, tool) in &mut registry.tools {
        if name == "ollama" {
            continue;
        }
        let mut spec = SystemSpec::parse(&local_spec(name, server)).unwrap();
        spec.transport = Transport::Plain;
        tool.spec = Arc::new(spec);
    }
    registry
}
