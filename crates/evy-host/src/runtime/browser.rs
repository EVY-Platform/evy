//! The owner's own browser, for the `browser` tool group: which browser the tools drive, and the
//! browser's own MCP server that the runtime starts to reach it.
//!
//! Everything browser-specific is `config/runtimes/browser.json`:
//!
//! | what | how |
//! | --- | --- |
//! | which browser | the owner's default browser when it is one of `browsers` (macOS: the `https` handler Launch Services records; Linux: `xdg-settings get default-web-browser`), else the first of `preference`; only one that is installed. None: EVY installs one where `app_install` says how (macOS, see `runtime::install::app`), then looks again; elsewhere the runtime does not start, and says so (`none_installed`) |
//! | which profile | the browser's own user data folder for this OS, in the owner's home: the browser the owner already uses, signed in as them. EVY never starts a browser |
//! | the server | `config/runtimes/browser/install.json` installs the pinned server, unmodified, with a Node of its own, in its own folder of EVY's installs (so neither runtime's install changes with it). `servers.<name>.args` attach it to the running browser (`--autoConnect` reads the profile's `DevToolsActivePort`) and turn off usage statistics and `CrUX` lookups; `env` turns off its update check |
//! | the first-time step | `first_step`, in plain words: what the owner does once when the server cannot attach. The engine shows it to the owner once in a turn when a browser step's reported failure carries one of the server's `unreachable` texts (`FirstStep`) |
//!
//! The browser tools are a required part: a browser or a server that cannot be had fails the
//! runtime's `prepare` or `start`. Every [`crate::config::HostConfig`] names its [`BrowserTarget`]; a
//! test names a profile of its own. Nothing here starts or stops a browser.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{HostConfig, Os};
use crate::contracts::load;
use crate::runtime::install::app::AppRecipe;
use crate::runtime::install::{self, HostEnvironment, Installed, Installer, Plan};
use crate::runtime::native_tools::{self, ToolGroup};
use crate::runtime::{ProgressSink, RuntimeKind, path_text};

const BROWSER_JSON: &str = include_str!("../../../../config/runtimes/browser.json");
const INSTALL_JSON: &str = include_str!("../../../../config/runtimes/browser/install.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    Chrome,
    Edge,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    install: InstallNames,
    placeholders: Placeholders,
    browsers: BTreeMap<Browser, Entry>,
    /// The order in which installed browsers are tried when the default is none of them.
    preference: Vec<Browser>,
    /// What the owner is told when no supported browser is installed.
    none_installed: HashMap<Os, String>,
    /// The browser EVY installs then; an OS without one has none it can install.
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
struct InstallNames {
    /// The install folder prefix.
    name: String,
    label: String,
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
    /// Its user data folder; `{home}` is the owner's home.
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
    /// How both runtimes name this server's tools: this prefix and the tool's own name.
    tools_prefix: String,
    /// After the install's own arguments; `{user_data_dir}` is the profile.
    args: Vec<String>,
    env: BTreeMap<String, String>,
    /// Texts of the server's replies that mean it could not attach to the browser.
    unreachable: Vec<String>,
}

/// The install recipe's `launch` section: each server's program and arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallLaunch {
    servers: BTreeMap<String, ServerLaunch>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerLaunch {
    program: String,
    args: Vec<String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    load(
        ("config/runtimes/browser.json", BROWSER_JSON),
        Catalog::validate,
    )
});

static PLAN: LazyLock<std::result::Result<Plan, String>> = LazyLock::new(|| {
    install::other_plan(&CATALOG.install.name, &CATALOG.install.label, INSTALL_JSON)
        .map_err(|e| format!("{e:#}"))
});

impl Catalog {
    fn validate(&self) -> Result<()> {
        let launch: InstallLaunch = install::launch_section(INSTALL_JSON)
            .context("config/runtimes/browser/install.json")?;
        let placeholder = |name: &str| format!("{{{name}}}");
        for (browser, entry) in &self.browsers {
            ensure!(
                self.servers.contains_key(&entry.server)
                    && launch.servers.contains_key(&entry.server),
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
            ensure!(!rules.tools_prefix.is_empty(), "{name} has no tools prefix");
        }
        Ok(())
    }
}

fn servers_plan() -> Result<&'static Plan> {
    PLAN.as_ref().map_err(|e| anyhow!("{e}"))
}

pub(crate) fn tools_prefixes() -> impl Iterator<Item = &'static str> {
    CATALOG.servers.values().map(|s| s.tools_prefix.as_str())
}

/// Which browser the browser tools attach to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserTarget {
    /// The owner's own, signed in as them.
    Owners,
    /// The browser running on this profile.
    Profile(BrowserChoice),
}

impl BrowserTarget {
    /// A profile in the data folder `data_dir` that no browser runs on: the browser server starts
    /// and can attach to nothing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn idle(data_dir: &Path) -> BrowserTarget {
        BrowserTarget::Profile(BrowserChoice {
            browser: CATALOG.preference[0],
            user_data_dir: data_dir.join(&CATALOG.placeholders.user_data_dir),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserChoice {
    pub browser: Browser,
    /// The profile's user data folder: the owner's own, or a test's throwaway one.
    pub user_data_dir: PathBuf,
}

/// The owner's browser on `os`: the default browser `default_id` when it is supported, else the
/// first of the preference, either only when `installed` finds it (the OS can name a default that
/// was removed). `home` is the owner's home.
pub(crate) fn choose(
    os: Os,
    home: &str,
    default_id: Option<&str>,
    installed: impl Fn(&Path) -> bool,
) -> Option<BrowserChoice> {
    let fill = |template: &str| {
        crate::contracts::fill(template, &[(CATALOG.placeholders.home.as_str(), home)])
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

/// Asks the OS for the owner's default browser, as the owner. `None` when it cannot tell.
fn probe_default(os: Os, home: &str, host: &HostEnvironment) -> Option<String> {
    let probe = &CATALOG.default_browser[&os];
    let program = probe.program.iter().find(|p| p.is_file())?;
    let output = std::process::Command::new(program)
        .args(
            probe
                .args
                .iter()
                .map(|a| crate::contracts::fill(a, &[(CATALOG.placeholders.home.as_str(), home)])),
        )
        .env_clear()
        .envs(host.vars().iter().map(|(k, v)| (k, v)))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    default_id(os, &String::from_utf8_lossy(&output.stdout))
}

fn owner_home(host: &HostEnvironment) -> Result<PathBuf> {
    native_tools::owner_home(host).context("the owner's home folder is not known")
}

/// The owner's browser, or `None` when no supported one is installed.
fn detect(host: &HostEnvironment) -> Result<Option<BrowserChoice>> {
    let os = Os::current()?;
    let home = owner_home(host)?;
    let home = path_text(&home)?;
    let default = probe_default(os, home, host);
    Ok(choose(os, home, default.as_deref(), Path::exists))
}

fn none_installed(os: Os) -> &'static str {
    &CATALOG.none_installed[&os]
}

/// The browser `find` finds, after `install` (`None` where EVY has none to install) when there
/// is none at first.
async fn find_or_install(
    os: Os,
    find: impl Fn() -> Result<Option<BrowserChoice>>,
    install: Option<impl Future<Output = Result<()>>>,
) -> Result<BrowserChoice> {
    if let Some(choice) = find()? {
        return Ok(choice);
    }
    if let Some(install) = install {
        install.await.context(none_installed(os))?;
    }
    find()?.context(none_installed(os))
}

async fn install_browser(
    install: &AppInstall,
    installer: &Installer,
    progress: &ProgressSink,
) -> Result<()> {
    let home = owner_home(installer.host())?;
    let home = [(CATALOG.placeholders.home.as_str(), path_text(&home)?)];
    let destination = PathBuf::from(crate::contracts::fill(&install.app.destination, &home));
    let label = &CATALOG.browsers[&install.browser].label;
    installer
        .install_app(&install.app, label, &destination, progress)
        .await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BrowserServer {
    /// The server's name in the runtime's profile.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub first_step: FirstStep,
}

/// What the owner does once when the browser server cannot attach, and the texts of the
/// server's replies that mean it could not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FirstStep {
    pub text: String,
    pub unreachable: Vec<String>,
}

impl FirstStep {
    /// `browser`'s step, through the server that drives it.
    pub(crate) fn of(browser: Browser) -> FirstStep {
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

pub(crate) fn server(choice: &BrowserChoice, installed: &Installed) -> Result<BrowserServer> {
    let entry = &CATALOG.browsers[&choice.browser];
    let rules = &CATALOG.servers[&entry.server];
    let launch: InstallLaunch = install::launch_section(INSTALL_JSON)?;
    let own = launch
        .servers
        .get(&entry.server)
        .with_context(|| format!("no launch for {}", entry.server))?;
    let profile = choice
        .user_data_dir
        .to_str()
        .context("the browser profile's path is not valid UTF-8")?;
    let mut args = own
        .args
        .iter()
        .map(|a| installed.fill(a, &[]))
        .collect::<Result<Vec<_>>>()?;
    args.extend(rules.args.iter().map(|a| {
        crate::contracts::fill(a, &[(CATALOG.placeholders.user_data_dir.as_str(), profile)])
    }));
    Ok(BrowserServer {
        name: entry.server.clone(),
        command: installed.fill(&own.program, &[])?,
        args,
        env: rules.env.clone(),
        first_step: FirstStep::of(choice.browser),
    })
}

/// The groups one launch activates, and the server of the browser group.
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
    /// What the last `prepare` resolved, for the `start` that follows it, so a launch looks for
    /// the browser once.
    prepared: Mutex<Option<LaunchGroups>>,
}

impl NativeLaunch {
    pub(crate) fn new(kind: RuntimeKind, config: &HostConfig) -> NativeLaunch {
        NativeLaunch {
            groups: config.settings.native_tools(kind).to_vec(),
            target: config.browser.clone(),
            prepared: Mutex::new(None),
        }
    }

    /// Installs the browser server, once there is a browser for it: the owner's own is installed
    /// first when they have none.
    pub(crate) async fn ensure(
        &self,
        installer: &Installer,
        progress: &ProgressSink,
    ) -> Result<()> {
        if self.target == BrowserTarget::Owners {
            let os = Os::current()?;
            let install = (CATALOG.app_install.get(&os))
                .map(|install| install_browser(install, installer, progress));
            find_or_install(os, || detect(installer.host()), install).await?;
        }
        installer.ensure(servers_plan()?, progress).await?;
        Ok(())
    }

    /// [`launch_groups`] on a blocking thread: finding the owner's default browser runs a system
    /// tool.
    pub(crate) async fn resolve(&self, installer: &Installer) -> Result<LaunchGroups> {
        let (groups, target) = (self.groups.clone(), self.target.clone());
        let installer = installer.clone();
        tokio::task::spawn_blocking(move || launch_groups(&groups, &installer, &target))
            .await
            .context("looking for the browser tools")?
    }

    /// Keeps what `prepare` resolved for the next [`Self::for_start`].
    pub(crate) fn keep(&self, launch: LaunchGroups) {
        *self.prepared() = Some(launch);
    }

    /// What `prepare` kept, once; a start with nothing kept (a restart) resolves again.
    pub(crate) async fn for_start(&self, installer: &Installer) -> Result<LaunchGroups> {
        let kept = self.prepared().take();
        match kept {
            Some(launch) => Ok(launch),
            None => self.resolve(installer).await,
        }
    }

    fn prepared(&self) -> MutexGuard<'_, Option<LaunchGroups>> {
        (self.prepared.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// What a launch would turn on with the browser server installed, which it need not be.
    #[cfg(test)]
    pub(crate) fn now(&self, installer: &Installer) -> LaunchGroups {
        seed_server(installer);
        launch_groups(&self.groups, installer, &self.target).unwrap()
    }
}

/// The groups one launch activates, with the server of the browser it drives. Fails, saying why,
/// when the browser server is not installed or there is no supported browser.
fn launch_groups(
    groups: &[ToolGroup],
    installer: &Installer,
    target: &BrowserTarget,
) -> Result<LaunchGroups> {
    let installed = installer.locate(servers_plan()?)?;
    let choice = match target {
        BrowserTarget::Owners => {
            detect(installer.host())?.context(none_installed(Os::current()?))?
        }
        BrowserTarget::Profile(choice) => choice.clone(),
    };
    Ok(LaunchGroups {
        groups: groups.to_vec(),
        browser: server(&choice, &installed)?,
    })
}

/// Makes the browser server pass for installed, with nothing downloaded.
#[cfg(test)]
pub(crate) fn seed_server(installer: &Installer) {
    installer.seed(servers_plan().unwrap());
}

/// The app EVY installs on macOS (the installer's tests).
#[cfg(test)]
pub(crate) fn macos_app() -> &'static AppRecipe {
    &CATALOG.app_install[&Os::Macos].app
}

#[cfg(test)]
pub(crate) fn fixture_server(installs: &Path) -> BrowserServer {
    let plan = servers_plan().unwrap();
    let installed = Installed::unchecked(plan, &plan.dir(installs)).unwrap();
    let BrowserTarget::Profile(choice) = BrowserTarget::idle(installs) else {
        unreachable!("a profile")
    };
    server(&choice, &installed).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        home: String,
        choices: Vec<ChoiceCase>,
        replies: Vec<ReplyCase>,
        server: ServerTemplate,
        /// One row per browser and OS; the profile path is the only part that varies.
        servers: Vec<ServerCase>,
        /// Read by the `install::app` tests.
        #[serde(rename = "app_install")]
        _app_install: serde::de::IgnoredAny,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ServerTemplate {
        leading_args: Vec<String>,
        trailing_args: Vec<String>,
        env: BTreeMap<String, String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ChoiceCase {
        name: String,
        os: Os,
        default_id: Option<String>,
        /// Paths that exist.
        installed: Vec<String>,
        /// `None`: no browser.
        expect: Option<Browser>,
        user_data_dir: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReplyCase {
        os: Os,
        reply: String,
        expect: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ServerCase {
        os: Os,
        browser: Browser,
        /// Follows `leading_args` and precedes `trailing_args`.
        profile: String,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/browser.json"
        ))
        .unwrap()
    }

    #[test]
    fn the_catalog_and_the_install_load() {
        assert!(!CATALOG.browsers.is_empty());
        let plan = servers_plan().unwrap();
        assert!(plan.versions().unwrap().len() >= CATALOG.servers.len());
        for runtime in RuntimeKind::ALL {
            let pinned = install::packaged(runtime).unwrap();
            assert_ne!(plan.identity(), pinned.identity(), "{runtime}");
        }
    }

    #[test]
    fn the_owners_default_browser_wins_and_installed_ones_follow() {
        let f = fixture();
        for case in &f.choices {
            let installed = |path: &Path| case.installed.iter().any(|p| Path::new(p) == path);
            let chosen = choose(case.os, &f.home, case.default_id.as_deref(), installed);
            match (&case.expect, chosen) {
                (Some(browser), Some(choice)) => {
                    assert_eq!(choice.browser, *browser, "{}", case.name);
                    assert_eq!(
                        choice.user_data_dir,
                        PathBuf::from(case.user_data_dir.as_deref().unwrap()),
                        "{}",
                        case.name
                    );
                }
                (None, None) => {}
                (want, got) => panic!("{}: want {want:?}, got {got:?}", case.name),
            }
        }
    }

    /// With no browser EVY installs one and looks again. Where it has none to install, or the
    /// install fails, the owner is told what to do; a browser found at once installs nothing.
    #[tokio::test]
    async fn without_a_browser_one_is_installed_and_chosen() {
        let BrowserTarget::Profile(choice) = BrowserTarget::idle(Path::new("data")) else {
            panic!("a profile");
        };
        for os in Os::ALL {
            let here = std::cell::Cell::new(false);
            let find = || Ok(here.get().then(|| choice.clone()));
            let install = async || {
                assert!(!here.replace(true), "installed once");
                Ok(())
            };
            assert_eq!(
                find_or_install(os, find, Some(install())).await.unwrap(),
                choice
            );
            assert_eq!(
                find_or_install(os, find, Some(install())).await.unwrap(),
                choice
            );

            here.set(false);
            let text = |error: anyhow::Error| format!("{error:#}");
            let fails = async { Err(anyhow!("no network")) };
            let failed = text(find_or_install(os, find, Some(fails)).await.unwrap_err());
            assert!(failed.contains("no network"), "{failed}");
            let useless = async { Ok(()) };
            let still = text(find_or_install(os, find, Some(useless)).await.unwrap_err());
            let nothing = None::<std::future::Ready<Result<()>>>;
            let none = text(find_or_install(os, find, nothing).await.unwrap_err());
            for error in [&failed, &still, &none] {
                assert!(error.starts_with(none_installed(os)), "{error}");
                for entry in CATALOG.browsers.values() {
                    assert!(error.contains(&entry.label), "{error}");
                }
            }
        }
        assert!(!CATALOG.app_install.contains_key(&Os::Linux));
    }

    #[test]
    fn the_default_browser_is_read_from_each_os_reply() {
        for case in fixture().replies {
            assert_eq!(
                default_id(case.os, &case.reply),
                case.expect,
                "{}",
                case.reply
            );
        }
    }

    #[test]
    fn server_flags_render_per_browser_and_os() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        let plan = servers_plan().unwrap();
        let installed = Installed::unchecked(plan, dir.path()).unwrap();
        let launch: InstallLaunch = install::launch_section(INSTALL_JSON).unwrap();
        let mut args = f.server.leading_args.clone();
        for case in &f.servers {
            args.truncate(f.server.leading_args.len());
            args.push(case.profile.clone());
            args.extend(f.server.trailing_args.iter().cloned());
            let choice = BrowserChoice {
                browser: case.browser,
                user_data_dir: PathBuf::from(crate::contracts::fill(
                    &CATALOG.browsers[&case.browser].user_data_dir[&case.os],
                    &[(CATALOG.placeholders.home.as_str(), f.home.as_str())],
                )),
            };
            let server = server(&choice, &installed).unwrap();
            let own = &launch.servers[&server.name];
            assert_eq!(server.args.len(), own.args.len() + args.len());
            assert_eq!(
                &server.args[own.args.len()..],
                args.as_slice(),
                "{:?} on {}",
                case.browser,
                case.os.as_str()
            );
            assert!(server.command.starts_with(dir.path().to_str().unwrap()));
            assert_eq!(server.env, f.server.env);
            assert_eq!(
                server.first_step.text,
                CATALOG.browsers[&case.browser].first_step
            );
            let marker = &CATALOG.servers[&server.name].unreachable[0];
            assert!(server.first_step.needed_for(&format!("Error: {marker}.")));
            assert!(!server.first_step.needed_for(&server.first_step.text));
        }
    }

    /// The browser group never drops out: without the server a launch fails, and says so.
    #[tokio::test]
    async fn a_launch_without_the_browser_server_fails() {
        let dir = tempfile::tempdir().unwrap();
        let config = HostConfig::new("browser", dir.path(), BrowserTarget::idle(dir.path()));
        let installer = Installer::new(dir.path(), &config.settings);
        for kind in RuntimeKind::ALL {
            let native = NativeLaunch::new(kind, &config);
            let error = native.resolve(&installer).await.unwrap_err();
            assert!(
                format!("{error:#}").contains(&CATALOG.install.label),
                "{error:#}"
            );
            assert!(native.for_start(&installer).await.is_err());
        }
    }

    /// A start after a prepare uses what the prepare found; a start with nothing kept looks
    /// again.
    #[tokio::test]
    async fn a_launch_looks_for_the_browser_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = HostConfig::new("browser", dir.path(), BrowserTarget::idle(dir.path()));
        let installer = Installer::new(dir.path(), &config.settings);
        let native = NativeLaunch::new(RuntimeKind::Hermes, &config);
        let installed = installer.seed(servers_plan().unwrap());
        native.keep(native.resolve(&installer).await.unwrap());
        std::fs::remove_dir_all(installed.dir()).unwrap();
        let launch = native.for_start(&installer).await.unwrap();
        assert_eq!(launch.groups, native.groups);
        let BrowserTarget::Profile(choice) = &config.browser else {
            panic!("a test names its own profile");
        };
        assert_eq!(launch.browser, server(choice, &installed).unwrap());
        assert!(
            native.for_start(&installer).await.is_err(),
            "a restart looks again"
        );
    }
}
