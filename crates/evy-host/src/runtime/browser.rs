//! The owner's own browser, for the `browser` tool group: which browser the tools drive, and the
//! browser's own MCP server that the runtime starts to reach it.
//!
//! Everything browser-specific is `config/runtimes/browser.json` (`Catalog`). `choose` picks the
//! browser, `BrowserServer` is the server that attaches to it, and `FirstStep` is what the owner
//! does once to let it. EVY never starts a browser.
//!
//! The browser tools are a required part: a browser or a server that cannot be had fails the
//! runtime's `prepare` or `start`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, ensure};
use evy_contracts::os::Os;
use evy_contracts::runtime_names::{
    Browser, BrowserChoice, BrowserTarget, RuntimeKind, ToolGroup, mcp_tool_name,
};
use evy_contracts::{embedded, load};
use serde::Deserialize;
use serde_json::Value;

use crate::config::{HostConfig, InstallSettings};
use crate::deps::app_install::{AppInstaller, AppRecipe};
use crate::deps::environment::HostEnvironment;
use crate::deps::progress::ProgressSink;
use crate::deps::toolset::Programs;
use crate::deps::{self, Purpose, command};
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
            ensure!(
                !entry.first_step.trim().is_empty(),
                "{browser:?} has no first step"
            );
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
                !rules.unreachable.is_empty(),
                "{name} names no unreachable text"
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
fn server_tool() -> &'static str {
    (deps::registry().ok())
        .and_then(|registry| registry.chosen(Purpose::BrowserTools))
        .expect("the packaged registry has a tool for the browser tools")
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
    Some(BrowserChoice {
        browser,
        user_data_dir: PathBuf::from(fill(&CATALOG.browsers[&browser].user_data_dir[&os])),
    })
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

fn none_installed(os: Os) -> &'static str {
    &CATALOG.none_installed[&os]
}

/// The browser `find` names, or the one EVY installs when it names none. `install` is `None` where
/// EVY has no browser to install: the runtime then does not start, and says so (`none_installed`).
async fn find_or_install<F: Future<Output = Result<Option<BrowserChoice>>>>(
    os: Os,
    find: impl Fn() -> F,
    install: Option<impl Future<Output = Result<()>>>,
) -> Result<BrowserChoice> {
    if let Some(choice) = find().await? {
        return Ok(choice);
    }
    if let Some(install) = install {
        install.await.context(none_installed(os))?;
    }
    find().await?.context(none_installed(os))
}

impl AppInstall {
    fn destination(&self, host: &HostEnvironment) -> Result<PathBuf> {
        let home = owner_home(host)?;
        let home = [(CATALOG.placeholders.home.as_str(), path_text(&home)?)];
        Ok(evy_contracts::fill(&self.app.destination, &home).into())
    }
}

async fn owners(
    programs: &ToolPrograms,
    apps: &AppInstaller,
    progress: &ProgressSink,
) -> Result<BrowserChoice> {
    let os = Os::current()?;
    let find = || detect(programs);
    let Some(install) = CATALOG.app_install.get(&os) else {
        return find_or_install(os, find, None::<std::future::Ready<Result<()>>>).await;
    };
    let destination = install.destination(programs.owner())?;
    apps.clear_app(&install.app, &destination).await?;
    let label = &CATALOG.browsers[&install.browser].label;
    let install = apps.install_app(&install.app, label, &destination, progress);
    find_or_install(os, find, Some(install)).await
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

/// What the owner does once when the browser server cannot attach, and the texts of the
/// server's replies that mean it could not. The engine shows the step once in a turn, when a browser
/// step's reported failure carries one of those texts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FirstStep {
    pub text: String,
    pub unreachable: Vec<String>,
}

impl FirstStep {
    /// `browser`'s step, through the server that drives it.
    fn of(browser: Browser) -> FirstStep {
        let entry = &CATALOG.browsers[&browser];
        FirstStep {
            text: entry.first_step.clone(),
            unreachable: CATALOG.servers[&entry.server].unreachable.clone(),
        }
    }

    /// The step of the browser tried first when the owner's default is none of them.
    #[cfg(feature = "test-support")]
    pub(crate) fn preferred() -> FirstStep {
        FirstStep::of(CATALOG.preference[0])
    }

    /// Whether `reply` says the server could not attach.
    pub(crate) fn needed_for(&self, reply: &str) -> bool {
        self.unreachable.iter().any(|marker| reply.contains(marker))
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

#[derive(Debug)]
pub(crate) struct LaunchGroups {
    pub groups: Vec<ToolGroup>,
    pub browser: BrowserServer,
}

/// Finds what each launch of one runtime turns on: its groups, and the browser they drive.
pub(crate) struct NativeLaunch {
    /// The groups the owner's settings turn on.
    pub(super) groups: Vec<ToolGroup>,
    target: BrowserTarget,
    server: ToolPrograms,
    apps: AppInstaller,
    /// The browser the last `prepare` found, for the `start` that follows it, so a launch looks for
    /// it once.
    prepared: Mutex<Option<BrowserChoice>>,
}

impl NativeLaunch {
    pub(crate) fn new(
        kind: RuntimeKind,
        config: &HostConfig,
        owner: HostEnvironment,
    ) -> NativeLaunch {
        NativeLaunch {
            groups: config.settings.native_tools(kind).to_vec(),
            target: config.browser.clone(),
            apps: AppInstaller::new(
                config.layout().install_work_dir(),
                *config.settings.install(),
                owner.clone(),
            ),
            server: ToolPrograms::new(server_tool(), config, owner),
            prepared: Mutex::new(None),
        }
    }

    /// The browser server and its Node.js, as they were last looked for.
    pub(super) fn programs(&self) -> Programs {
        self.server.found()
    }

    pub(crate) async fn ensure(&self, progress: &ProgressSink) -> Result<LaunchGroups> {
        let choice = match &self.target {
            BrowserTarget::Owners => owners(&self.server, &self.apps, progress).await?,
            BrowserTarget::Profile(choice) => choice.clone(),
        };
        let programs = self.server.ensure(progress).await?;
        let launch = self.launch(&choice, &programs)?;
        *self.prepared() = Some(choice);
        Ok(launch)
    }

    fn launch(&self, choice: &BrowserChoice, programs: &Programs) -> Result<LaunchGroups> {
        let owner_path = native_tools::owner_path(self.server.owner())
            .context("the owner's search path is not known")?;
        Ok(LaunchGroups {
            groups: self.groups.clone(),
            browser: server(choice, programs, &owner_path)?,
        })
    }

    /// What a start launches. The browser the last `prepare` found serves one start: the next (a
    /// restart) looks for the browser again.
    pub(crate) async fn for_start(&self) -> Result<LaunchGroups> {
        let kept = self.prepared().take();
        let programs = self.server.for_start().await?;
        let choice = match (kept, &self.target) {
            (Some(choice), _) => choice,
            (None, BrowserTarget::Owners) => {
                (detect(&self.server).await?).context(none_installed(Os::current()?))?
            }
            (None, BrowserTarget::Profile(choice)) => choice.clone(),
        };
        self.launch(&choice, &programs)
    }

    fn prepared(&self) -> MutexGuard<'_, Option<BrowserChoice>> {
        (self.prepared.lock()).unwrap_or_else(PoisonError::into_inner)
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
        self.launch(choice, &programs).unwrap()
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
