//! The owner's own browser, for the `browser` tool group: which browser the tools drive, and the
//! browser's own MCP server that the runtime starts to reach it.
//!
//! Everything browser-specific is `config/runtimes/browser.json` (`Catalog`). `choose` picks the
//! browser, `BrowserServer` is the server that attaches to it, and `FirstStep` is what the owner
//! does to let it. EVY never starts a browser.
//!
//! An agent starts without either: it has no browser tools when the server cannot be installed
//! (`BrowserTools::Off`), and a browser is only needed at the first call of one of them.

use std::collections::{BTreeMap, HashMap};
use std::env::consts::ARCH;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Context, Result, anyhow, ensure};
use evy_contracts::os::Os;
use evy_contracts::runtime_names::{
    Browser, BrowserChoice, BrowserTarget, RuntimeKind, ToolGroup, mcp_tool_name,
};
use evy_contracts::{embedded, load};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::config::{HostConfig, InstallSettings};
use crate::deps::app_install::{AppInstaller, AppRecipe};
use crate::deps::environment::HostEnvironment;
use crate::deps::installs::MESSAGES;
use crate::deps::progress::ProgressSink;
use crate::deps::toolset::Programs;
use crate::deps::{self, InstallHolds, Purpose, command};
use crate::disk::path_text;
use crate::runtime::native_tools;
use crate::runtime::programs::{NODE, ToolPrograms};

const BROWSER_JSON: &str = include_str!("../../../../config/runtimes/browser.json");
const LAUNCH_JSON: &str = include_str!("../../../../config/runtimes/browser/launch.json");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    placeholders: Placeholders,
    browsers: BTreeMap<Browser, Entry>,
    /// The order in which installed browsers are tried when the default is none of them.
    preference: Vec<Browser>,
    none_installed: HashMap<Os, String>,
    /// The same where one of the browsers has no build for arm64.
    none_installed_arm64: HashMap<Os, String>,
    /// An OS without an entry has no browser EVY can install.
    app_install: HashMap<Os, AppInstall>,
    default_browser: HashMap<Os, DefaultProbe>,
    launch_services: LaunchServices,
    servers: BTreeMap<String, ServerRules>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppInstall {
    browser: Browser,
    app: AppRecipe,
}

/// The names of the placeholders the resource fills, written `{name}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Placeholders {
    home: String,
    user_data_dir: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    label: String,
    /// The MCP server that drives it (a key of `servers`).
    server: String,
    /// How the OS names it as the default browser (bundle ids, desktop entries).
    ids: HashMap<Os, Vec<String>>,
    /// Any of these existing means it is installed; `{home}` is the owner's home.
    installed: HashMap<Os, Vec<String>>,
    /// Its own user data folder, which the owner already uses and is signed in to; `{home}` is the
    /// owner's home.
    user_data_dir: HashMap<Os, String>,
    /// What the owner does once so the server can attach.
    first_step: String,
    /// What the owner does once when macOS keeps the server away from the browser's folder.
    blocked_step: String,
    /// What the owner does each time the server attaches.
    waiting_step: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultProbe {
    /// The first that exists runs.
    program: Vec<PathBuf>,
    /// `{home}` is the owner's home.
    args: Vec<String>,
    reply: ProbeReply,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProbeReply {
    /// Launch Services' handlers as JSON.
    LaunchServices,
    /// The id alone, on the first line.
    Line,
}

/// Where Launch Services records the handler of a URL scheme.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchServices {
    handlers: String,
    scheme: String,
    /// The schemes whose handler is the default browser, the first that has one wins.
    schemes: Vec<String>,
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerRules {
    /// `{user_data_dir}` is the profile.
    args: Vec<String>,
    env: BTreeMap<String, String>,
    /// Texts of the server's replies that mean it could not attach to the browser.
    unreachable: Vec<String>,
    /// Those that mean macOS did not let it read the browser's folder. Such a reply has one of
    /// `unreachable` too.
    blocked: Vec<String>,
    /// Those that mean the browser asked the owner to let it attach, and got no answer.
    waiting: Vec<String>,
}

/// `config/runtimes/browser/launch.json`: how each server runs. Its strings name `{chrome_server}` and
/// `{node_bin}`, the program found and the folder of its Node.js, and `{owner_path}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserLaunch {
    servers: BTreeMap<String, ServerLaunch>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerLaunch {
    program: String,
    /// Besides that of its [`ServerRules`].
    env: BTreeMap<String, String>,
}

static LAUNCH: LazyLock<BrowserLaunch> =
    LazyLock::new(|| embedded("config/runtimes/browser/launch.json", LAUNCH_JSON));

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    load(
        ("config/runtimes/browser.json", BROWSER_JSON),
        Catalog::validate,
    )
});

impl Catalog {
    fn validate(&self) -> Result<()> {
        let placeholder = |name: &str| format!("{{{name}}}");
        for (browser, entry) in &self.browsers {
            ensure!(
                self.servers.contains_key(&entry.server)
                    && LAUNCH.servers.contains_key(&entry.server),
                "{browser:?} names an unknown server {}",
                entry.server
            );
            for os in Os::ALL {
                ensure!(
                    entry.ids.get(&os).is_some_and(|ids| !ids.is_empty()),
                    "{browser:?} has no {} id",
                    os.as_str()
                );
                ensure!(
                    entry
                        .installed
                        .get(&os)
                        .is_some_and(|paths| !paths.is_empty()),
                    "{browser:?} has no {} install path",
                    os.as_str()
                );
                ensure!(
                    entry
                        .user_data_dir
                        .get(&os)
                        .is_some_and(|dir| dir.contains(&placeholder(&self.placeholders.home))),
                    "{browser:?} needs a {} user data folder in the owner's home",
                    os.as_str()
                );
            }
            for (step, what) in [
                (&entry.first_step, "first step"),
                (&entry.blocked_step, "step for macOS's own block"),
                (&entry.waiting_step, "step for its own prompt"),
            ] {
                ensure!(!step.trim().is_empty(), "{browser:?} has no {what}");
            }
        }
        let mut listed = self.preference.clone();
        listed.sort();
        listed.dedup();
        ensure!(
            listed.len() == self.preference.len() && listed.iter().eq(self.browsers.keys()),
            "preference must list every browser once"
        );
        for os in Os::ALL {
            ensure!(
                self.default_browser.contains_key(&os),
                "no default browser probe for {}",
                os.as_str()
            );
        }
        for os in Os::ALL {
            ensure!(
                self.none_installed
                    .get(&os)
                    .is_some_and(|text| !text.is_empty()),
                "nothing to say when {} has no browser",
                os.as_str()
            );
        }
        for (os, install) in &self.app_install {
            install.app.validate()?;
            ensure!(
                self.browsers
                    .get(&install.browser)
                    .is_some_and(|entry| entry.installed[os].contains(&install.app.destination)),
                "{} is not where an installed {:?} is looked for",
                install.app.destination,
                install.browser
            );
        }
        for (name, rules) in &self.servers {
            ensure!(
                rules
                    .args
                    .iter()
                    .any(|a| a.contains(&placeholder(&self.placeholders.user_data_dir))),
                "{name} must attach to the profile ({})",
                placeholder(&self.placeholders.user_data_dir)
            );
            ensure!(
                ![&rules.unreachable, &rules.blocked, &rules.waiting].contains(&&vec![]),
                "{name} names no text for a browser that it cannot reach, that macOS blocks, or that waits \
                 for me"
            );
        }
        native_tools::check_browser_tools(|tool| self.is_server_tool(tool))
    }

    fn is_server_tool(&self, tool: &str) -> bool {
        self.servers
            .keys()
            .any(|server| tool.starts_with(&mcp_tool_name(server, "")))
    }
}

/// The tool that `config/dependencies.json` chooses for the browser tools.
pub(crate) fn server_tool() -> &'static str {
    (deps::registry().ok())
        .and_then(|registry| registry.chosen(Purpose::BrowserTools))
        .expect("the packaged registry has a tool for the browser tools")
}

/// The browser server, after what it runs from: the order they are installed in.
pub(crate) fn server_programs() -> Vec<&'static str> {
    let registry = deps::registry();
    let tools = registry.and_then(|registry| registry.needed_first(server_tool()));
    tools.unwrap_or_default()
}

/// `tool` was not installed, for `reason`.
fn why_not(tool: &str, reason: &str) -> String {
    let label = deps::registry().and_then(|registry| registry.label(tool));
    let values = [("tool", label.unwrap_or(tool)), ("reason", reason)];
    evy_contracts::fill(&MESSAGES.why_not, &values)
}

/// Puts a browser that the tools can drive in `home`, as its installer does.
#[cfg(test)]
pub(crate) fn put_browser(home: &Path) {
    let browser = expected(Os::current().unwrap(), "").browser;
    let mut places = CATALOG.browsers[&browser].installed[&Os::current().unwrap()].iter();
    let place = places.find_map(|place| place.strip_prefix("{home}/"));
    std::fs::create_dir_all(home.join(place.unwrap())).unwrap();
}

#[cfg(test)]
pub(crate) fn is_server_tool(tool: &str) -> bool {
    CATALOG.is_server_tool(tool)
}

/// A profile no browser runs on: the browser server starts and can attach to nothing.
#[cfg(any(test, feature = "test-support"))]
pub fn idle_target(data_dir: &Path) -> BrowserTarget {
    BrowserTarget::Profile(BrowserChoice {
        browser: CATALOG.preference[0],
        user_data_dir: data_dir.join(&CATALOG.placeholders.user_data_dir),
    })
}

/// The default browser `default_id` when it is supported, else the first of the preference,
/// either only when `installed` finds it (the OS can name a default that was removed).
fn choose(
    os: Os,
    home: &str,
    default_id: Option<&str>,
    installed: impl Fn(&Path) -> bool,
) -> Option<BrowserChoice> {
    let fill = |template: &str| {
        evy_contracts::fill(template, &[(CATALOG.placeholders.home.as_str(), home)])
    };
    let by_default = default_id.and_then(|id| {
        CATALOG.browsers.iter().find_map(|(browser, entry)| {
            entry.ids[&os]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(id.trim()))
                .then_some(*browser)
        })
    });
    let browser = (by_default.into_iter())
        .chain(CATALOG.preference.iter().copied())
        .find(|browser| {
            CATALOG.browsers[browser].installed[&os]
                .iter()
                .any(|path| installed(Path::new(&fill(path))))
        })?;
    Some(with_own_folder(browser, os, home))
}

/// `browser`, with the folder it keeps its user data in.
fn with_own_folder(browser: Browser, os: Os, home: &str) -> BrowserChoice {
    let folder = &CATALOG.browsers[&browser].user_data_dir[&os];
    let home = [(CATALOG.placeholders.home.as_str(), home)];
    BrowserChoice {
        browser,
        user_data_dir: evy_contracts::fill(folder, &home).into(),
    }
}

/// The browser to come where there is none: the one EVY installs, else the first of the preference.
fn expected(os: Os, home: &str) -> BrowserChoice {
    let evys = CATALOG.app_install.get(&os).map(|install| install.browser);
    with_own_folder(evys.unwrap_or(CATALOG.preference[0]), os, home)
}

fn default_id(os: Os, reply: &str) -> Option<String> {
    match CATALOG.default_browser[&os].reply {
        ProbeReply::Line => reply
            .lines()
            .next()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        ProbeReply::LaunchServices => {
            let ls = &CATALOG.launch_services;
            let handlers: Value = serde_json::from_str(reply).ok()?;
            let handlers = handlers.get(&ls.handlers)?.as_array()?;
            ls.schemes.iter().find_map(|scheme| {
                handlers
                    .iter()
                    .find(|h| h.get(&ls.scheme).and_then(Value::as_str) == Some(scheme.as_str()))
                    .and_then(|h| h.get(&ls.role))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        }
    }
}

/// What the system says of the default browser. The command gets the owner's whole environment, not
/// the allow-list.
async fn ask(
    probe: &DefaultProbe,
    home: &str,
    owner: &HostEnvironment,
    settings: &InstallSettings,
) -> Option<String> {
    let limit = settings.default_browser_timeout;
    let program = probe.program.iter().find(|p| p.is_file())?;
    let mut argv = vec![path_text(program).ok()?.to_owned()];
    let home_value = [(CATALOG.placeholders.home.as_str(), home)];
    argv.extend((probe.args.iter()).map(|a| evy_contracts::fill(a, &home_value)));
    let output =
        (command::output(settings, &argv, Path::new(home), owner.vars(), limit).await).ok()?;
    (output.status.success()).then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn owner_home(host: &HostEnvironment) -> Result<PathBuf> {
    native_tools::owner_home(host).context("the owner's home folder is not known")
}

/// The browser of the owner whose tools `programs` are.
async fn detect(programs: &ToolPrograms) -> Result<Option<BrowserChoice>> {
    let os = Os::current()?;
    let home = owner_home(programs.owner())?;
    let home = path_text(&home)?;
    let settings = programs.install_settings();
    let default = (ask(
        &CATALOG.default_browser[&os],
        home,
        programs.owner(),
        settings,
    )
    .await)
        .and_then(|reply| default_id(os, &reply));
    Ok(choose(os, home, default.as_deref(), Path::exists))
}

/// What to do without a browser on `os` with a processor of `arch`.
fn none_installed(os: Os, arch: &str) -> &'static str {
    let arm64 = CATALOG.none_installed_arm64.get(&os);
    arm64
        .filter(|_| arch == ARM64)
        .unwrap_or(&CATALOG.none_installed[&os])
}

/// What Rust calls the processor of `none_installed_arm64`.
const ARM64: &str = "aarch64";

/// Whether any browser the tools can drive is installed for the owner whose home is `home`. Only looks
/// at paths.
fn installed(os: Os, home: &str) -> bool {
    choose(os, home, None, Path::exists).is_some()
}

/// The browsers of the owner that the tools can drive, and the install of the one EVY brings where there
/// is none.
#[derive(Clone, Debug)]
pub(crate) struct OwnersBrowsers {
    os: Os,
    home: String,
    apps: AppInstaller,
}

impl OwnersBrowsers {
    pub(crate) fn new(config: &HostConfig, owner: &HostEnvironment) -> Result<OwnersBrowsers> {
        Ok(OwnersBrowsers {
            os: Os::current()?,
            home: path_text(&owner_home(owner)?)?.to_owned(),
            apps: AppInstaller::new(
                config.layout().install_work_dir(),
                *config.settings.install(),
                owner.clone(),
            ),
        })
    }

    /// Whether there is one. Only looks at paths, which can block.
    pub(crate) fn any(&self) -> bool {
        installed(self.os, &self.home)
    }

    /// The name of the one that EVY installs, or names first where it has none to install.
    pub(crate) fn expected_label(&self) -> &'static str {
        &CATALOG.browsers[&expected(self.os, &self.home).browser].label
    }

    /// What I do myself where EVY has none to install, in sentences without the last full stop.
    pub(crate) fn by_hand(&self) -> Option<&'static str> {
        let evys = CATALOG.app_install.contains_key(&self.os);
        (!evys).then(|| none_installed(self.os, ARCH))
    }

    /// Installs the one EVY brings, unless there is one. The error says why there is still none.
    pub(crate) async fn install(&self, progress: &ProgressSink) -> Result<()> {
        let install = CATALOG.app_install.get(&self.os).map(async |install| {
            let home = [(CATALOG.placeholders.home.as_str(), self.home.as_str())];
            let destination = evy_contracts::fill(&install.app.destination, &home);
            let label = &CATALOG.browsers[&install.browser].label;
            (self.apps)
                .install_app(&install.app, label, Path::new(&destination), progress)
                .await
        });
        install_browser(self.os, || self.any(), install).await
    }
}

/// Has `install` bring a browser, unless `find` finds one. `None`: EVY has none for this `os`.
async fn install_browser(
    os: Os,
    find: impl Fn() -> bool,
    install: Option<impl Future<Output = Result<()>>>,
) -> Result<()> {
    if find() {
        return Ok(());
    }
    if let Some(install) = install {
        install.await?;
    }
    ensure!(find(), none_installed(os, ARCH));
    Ok(())
}

/// The browser server found on this computer, on the Node.js found. It attaches to the running browser:
/// `--autoConnect` reads the profile's `DevToolsActivePort`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BrowserServer {
    /// The server's name in the runtime's profile.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The only tools of the server the model sees, by the server's own names.
    pub tools: Vec<String>,
    pub first_step: FirstStep,
}

/// What the owner does when the browser server cannot attach, and the texts of the server's replies that
/// mean it could not. The engine shows each step once in a turn, when a browser step's reported failure
/// carries one of its texts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FirstStep {
    /// Once, so that it can at all.
    text: String,
    unreachable: Vec<String>,
    /// Once, on macOS, which keeps an app out of another one's data until its owner allows it.
    blocked_text: String,
    blocked: Vec<String>,
    /// Each time it attaches: the browser asks.
    waiting_text: String,
    waiting: Vec<String>,
}

/// The step that a reply of the server calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hint<'a> {
    First(&'a str),
    /// macOS keeps the server away from the browser.
    Blocked(&'a str),
    /// The browser waits for the owner's answer to its own prompt.
    Waiting(&'a str),
}

impl FirstStep {
    /// `browser`'s steps, through the server that drives it.
    fn of(browser: Browser) -> FirstStep {
        let entry = &CATALOG.browsers[&browser];
        let rules = &CATALOG.servers[&entry.server];
        FirstStep {
            text: entry.first_step.clone(),
            unreachable: rules.unreachable.clone(),
            blocked_text: entry.blocked_step.clone(),
            blocked: rules.blocked.clone(),
            waiting_text: entry.waiting_step.clone(),
            waiting: rules.waiting.clone(),
        }
    }

    /// What `reply` calls for. `None`: it does not say that the server could not attach.
    pub(crate) fn needed_for(&self, reply: &str) -> Option<Hint<'_>> {
        let says = |markers: &[String]| markers.iter().any(|marker| reply.contains(marker));
        if says(&self.waiting) {
            return Some(Hint::Waiting(&self.waiting_text));
        }
        if says(&self.blocked) {
            return Some(Hint::Blocked(&self.blocked_text));
        }
        says(&self.unreachable).then_some(Hint::First(&self.text))
    }
}

/// The server of `choice` that `programs` holds, for the owner whose search path is `owner_path`.
fn server(choice: &BrowserChoice, programs: &Programs, owner_path: &str) -> Result<BrowserServer> {
    let entry = &CATALOG.browsers[&choice.browser];
    let rules = &CATALOG.servers[&entry.server];
    let launch = &LAUNCH.servers[&entry.server];
    let profile =
        (choice.user_data_dir.to_str()).context("the browser profile's path is not valid UTF-8")?;
    let values = [
        (
            "chrome_server",
            path_text(&programs.get(server_tool())?.program)?,
        ),
        ("node_bin", path_text(programs.folder(NODE)?)?),
        ("owner_path", owner_path),
    ];
    let mut env = rules.env.clone();
    env.extend(
        (launch.env.iter())
            .map(|(name, value)| (name.clone(), evy_contracts::fill(value, &values))),
    );
    let profile = [(CATALOG.placeholders.user_data_dir.as_str(), profile)];
    Ok(BrowserServer {
        name: entry.server.clone(),
        command: evy_contracts::fill(&launch.program, &values),
        args: (rules.args.iter())
            .map(|a| evy_contracts::fill(a, &profile))
            .collect(),
        env,
        tools: native_tools::server_tools(&mcp_tool_name(&entry.server, "")),
        first_step: FirstStep::of(choice.browser),
    })
}

/// The browser tools of one launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrowserTools {
    On {
        server: BrowserServer,
        /// The owner has a browser the tools can drive.
        installed: bool,
    },
    /// The launch has none of them.
    Off(Off),
}

/// Why there is no browser server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Off {
    /// In a sentence, without its full stop.
    pub reason: String,
    /// The whole error.
    pub details: String,
}

impl BrowserTools {
    pub(crate) fn server(&self) -> Option<&BrowserServer> {
        match self {
            BrowserTools::On { server, .. } => Some(server),
            BrowserTools::Off(_) => None,
        }
    }

    pub(crate) fn off(&self) -> Option<&Off> {
        match self {
            BrowserTools::On { .. } => None,
            BrowserTools::Off(off) => Some(off),
        }
    }

    /// Those of a launch that attaches to nothing, with the browser tried first.
    #[cfg(feature = "test-support")]
    pub(crate) fn preferred(installed: bool) -> BrowserTools {
        let first_step = FirstStep::of(CATALOG.preference[0]);
        BrowserTools::On {
            server: BrowserServer {
                name: CATALOG.browsers[&CATALOG.preference[0]].server.clone(),
                command: String::new(),
                args: Vec::new(),
                env: BTreeMap::new(),
                tools: Vec::new(),
                first_step,
            },
            installed,
        }
    }
}

#[derive(Debug)]
pub(crate) struct LaunchGroups {
    pub groups: Vec<ToolGroup>,
    pub browser: BrowserTools,
}

/// Finds what each launch of one runtime turns on: its groups, and the browser they drive.
pub(crate) struct NativeLaunch {
    /// The groups the owner's settings turn on.
    pub(super) groups: Vec<ToolGroup>,
    target: BrowserTarget,
    server: ToolPrograms,
    /// What the last `prepare` found, for the `start` that follows it, so a launch looks once.
    prepared: Mutex<Option<Prepared>>,
    /// The last install of the server.
    install: Mutex<Option<ServerInstall>>,
}

/// The browser that was found, unless the server could not be had.
type Prepared = Result<Option<BrowserChoice>, Off>;

/// An install of the browser server, which can be ended while the rest of its `prepare` goes on.
#[derive(Clone, Debug, Default)]
pub struct ServerInstall {
    /// Cancelled once it is over, too.
    end: CancellationToken,
    /// Why it was ended.
    why: Arc<OnceLock<String>>,
}

impl ServerInstall {
    /// `work` to its end. The error is why it was ended before.
    pub(super) async fn run<T>(&self, work: impl Future<Output = T>) -> Result<T, String> {
        let _over = self.end.clone().drop_guard();
        let done = self.end.run_until_cancelled(work).await;
        done.ok_or_else(|| self.why.get().cloned().unwrap_or_default())
    }

    pub(super) fn runs(&self) -> bool {
        !self.end.is_cancelled()
    }

    pub(crate) fn stop(&self, why: String) {
        self.why.get_or_init(|| why);
        self.end.cancel();
    }
}

impl NativeLaunch {
    pub(crate) fn new(
        kind: RuntimeKind,
        config: &HostConfig,
        owner: HostEnvironment,
        holds: InstallHolds,
    ) -> NativeLaunch {
        NativeLaunch {
            groups: config.settings.native_tools(kind).to_vec(),
            target: config.browser.clone(),
            server: ToolPrograms::new(server_tool(), config, owner, holds),
            prepared: Mutex::new(None),
            install: Mutex::new(None),
        }
    }

    /// The browser server and its Node.js, as they were last looked for.
    pub(super) fn programs(&self) -> Programs {
        self.server.found()
    }

    /// Installs the server where it is missing, and no browser. A server that cannot be had turns the
    /// tools off for this launch: it fails only when the owner's home or search path is not known.
    pub(crate) async fn ensure(&self, progress: &ProgressSink) -> Result<LaunchGroups> {
        let programs = self.install_server(progress).await;
        let browser = self.find().await?;
        let launch = self.launch(browser.as_ref(), programs.as_ref())?;
        *self.prepared() = Some(programs.map(|_| browser));
        Ok(launch)
    }

    /// Tries it each time, however short ago it failed: I am told that the next start does.
    async fn install_server(&self, progress: &ProgressSink) -> Result<Programs, Off> {
        for tool in server_programs() {
            self.server.holds().end_wait(tool);
        }
        let install = ServerInstall::default();
        *self.last_install() = Some(install.clone());
        let ended = install.run(self.server.ensure(progress)).await;
        (ended.unwrap_or_else(|why| Err(anyhow!(why_not(server_tool(), &why)))))
            .map_err(|error| self.off(&error))
    }

    /// The install of the server that runs now.
    pub(super) fn install(&self) -> Option<ServerInstall> {
        self.last_install().clone().filter(ServerInstall::runs)
    }

    /// Why there is no server, after `error`: what was not installed says it best.
    fn off(&self, error: &anyhow::Error) -> Off {
        let not_installed = (server_programs().into_iter())
            .find_map(|tool| Some(why_not(tool, &self.server.holds().why(tool)?)));
        Off {
            reason: not_installed.unwrap_or_else(|| error.to_string()),
            details: format!("{error:#}"),
        }
    }

    /// The browser the tools drive. `None`: the owner has none of them.
    async fn find(&self) -> Result<Option<BrowserChoice>> {
        match &self.target {
            BrowserTarget::Owners => detect(&self.server).await,
            BrowserTarget::Profile(choice) => Ok(Some(choice.clone())),
        }
    }

    /// Without a browser, the server is given the folder of the one EVY expects to come.
    fn launch(
        &self,
        browser: Option<&BrowserChoice>,
        programs: Result<&Programs, &Off>,
    ) -> Result<LaunchGroups> {
        let owner_path = native_tools::owner_path(self.server.owner())
            .context("the owner's search path is not known")?;
        let tools = match programs {
            Err(off) => BrowserTools::Off(off.clone()),
            Ok(programs) => {
                let expected = match browser {
                    Some(choice) => choice.clone(),
                    None => expected(
                        Os::current()?,
                        path_text(&owner_home(self.server.owner())?)?,
                    ),
                };
                BrowserTools::On {
                    server: server(&expected, programs, &owner_path)?,
                    installed: browser.is_some(),
                }
            }
        };
        Ok(LaunchGroups {
            groups: self.groups.clone(),
            browser: tools,
        })
    }

    /// What a start launches. What the last `prepare` found serves one start: the next (a restart)
    /// looks again. Installs nothing.
    pub(crate) async fn for_start(&self) -> Result<LaunchGroups> {
        let kept = self.prepared().take();
        let programs = match &kept {
            Some(Err(off)) => Err(off.clone()),
            _ => (self.server.now().await).map_err(|error| self.off(&error)),
        };
        let browser = match kept {
            Some(Ok(browser)) => browser,
            _ => self.find().await?,
        };
        self.launch(browser.as_ref(), programs.as_ref())
    }

    fn prepared(&self) -> MutexGuard<'_, Option<Prepared>> {
        (self.prepared.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn last_install(&self) -> MutexGuard<'_, Option<ServerInstall>> {
        (self.install.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn home(&self) -> &Path {
        self.server.home()
    }

    /// The launch with the server its home would hold, which nothing looks for.
    #[cfg(test)]
    pub(crate) fn now(&self) -> LaunchGroups {
        let BrowserTarget::Profile(choice) = &self.target else {
            panic!("a test names its own profile");
        };
        let programs = crate::runtime::fake_home::programs(self.home());
        self.launch(Some(choice), Ok(&programs)).unwrap()
    }
}

#[cfg(test)]
pub(crate) fn macos_app() -> &'static AppRecipe {
    &CATALOG.app_install[&Os::Macos].app
}

#[cfg(test)]
pub(crate) fn fixture_server(home: &Path) -> BrowserServer {
    let BrowserTarget::Profile(choice) = idle_target(home) else {
        unreachable!("a profile")
    };
    let programs = crate::runtime::fake_home::programs(home);
    server(&choice, &programs, "/usr/bin").unwrap()
}

#[cfg(test)]
mod tests;
