//! The owner's own browser, for the `browser` tool group: which browser the tools drive, and the
//! browser's own MCP server that the runtime starts to reach it.
//!
//! Everything browser-specific is `config/runtimes/browser.json`:
//!
//! | what | how |
//! | --- | --- |
//! | which browser | the owner's default browser when it is one of `browsers` (macOS: the `https` handler Launch Services records; Linux: `xdg-settings get default-web-browser`), else the first of `preference` that is installed. None: browser support is not downloaded, the group is unavailable and the launch logs why |
//! | which profile | the browser's own user data folder for this OS, in the owner's home: the browser the owner already uses, signed in as them. EVY never starts a browser |
//! | the server | `config/runtimes/browser/install.json` installs the pinned server, unmodified, with a Node of its own, in its own folder of EVY's installs (so neither runtime's install changes with it). `servers.<name>.args` attach it to the running browser (`--autoConnect` reads the profile's `DevToolsActivePort`) and turn off usage statistics and `CrUX` lookups; `env` turns off its update check |
//! | the first-time step | `first_step`, in plain words: what the owner does once when the server cannot attach. The engine shows it to the owner once in a turn when a browser step's reported failure carries one of the server's `unreachable` texts (`FirstStep`) |
//!
//! Tests choose a throwaway browser profile with [`BrowserChoice`] in
//! [`crate::config::HostConfig::browser`]; nothing here starts or stops a browser.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::LogSink;
use crate::config::{HostConfig, Os};
use crate::runtime::install::{self, HostEnvironment, Installed, Installer, Plan};
use crate::runtime::native_tools::ToolGroup;
use crate::runtime::{ProgressSink, RuntimeKind};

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
    home_variable: String,
    placeholders: Placeholders,
    browsers: BTreeMap<Browser, Entry>,
    /// The order in which installed browsers are tried when the default is none of them.
    preference: Vec<Browser>,
    default_browser: HashMap<Os, DefaultProbe>,
    launch_services: LaunchServices,
    servers: BTreeMap<String, ServerRules>,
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
    let catalog: Catalog = serde_json::from_str(BROWSER_JSON)
        .unwrap_or_else(|e| panic!("config/runtimes/browser.json: {e}"));
    catalog
        .validate()
        .unwrap_or_else(|e| panic!("config/runtimes/browser.json: {e:#}"));
    catalog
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserChoice {
    pub browser: Browser,
    /// The profile's user data folder: the owner's own, or a test's throwaway one.
    pub user_data_dir: PathBuf,
}

/// The owner's browser on `os`: the default browser `default_id` when it is supported, else the
/// first of the preference that `installed` finds. `home` is the owner's home.
pub(crate) fn choose(
    os: Os,
    home: &str,
    default_id: Option<&str>,
    installed: impl Fn(&Path) -> bool,
) -> Result<BrowserChoice> {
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
    let browser = by_default
        .or_else(|| {
            CATALOG.preference.iter().copied().find(|browser| {
                CATALOG.browsers[browser].installed[&os]
                    .iter()
                    .any(|path| installed(Path::new(&fill(path))))
            })
        })
        .with_context(|| {
            let labels: Vec<&str> = CATALOG
                .preference
                .iter()
                .map(|b| CATALOG.browsers[b].label.as_str())
                .collect();
            format!(
                "the browser tools need {}, and none is installed",
                labels.join(" or ")
            )
        })?;
    Ok(BrowserChoice {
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

fn detect(host: &HostEnvironment) -> Result<BrowserChoice> {
    let os = Os::current()?;
    let home = host
        .get(&CATALOG.home_variable)
        .context("the owner's home folder is not known")?;
    let default = probe_default(os, &home, host);
    choose(os, &home, default.as_deref(), Path::exists)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BrowserServer {
    /// The server's name in the runtime's profile.
    pub name: String,
    /// How both runtimes name the server's tools: this prefix and the tool's own name.
    pub tools_prefix: String,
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
        tools_prefix: rules.tools_prefix.clone(),
        command: installed.fill(&own.program, &[])?,
        args,
        env: rules.env.clone(),
        first_step: FirstStep::of(choice.browser),
    })
}

/// The groups one launch activates, and the browser server when the browser group is among them.
#[derive(Debug, Default)]
pub(crate) struct LaunchGroups {
    pub groups: Vec<ToolGroup>,
    pub browser: Option<BrowserServer>,
}

impl LaunchGroups {
    pub(crate) fn first_step(&self) -> Option<FirstStep> {
        self.browser
            .as_ref()
            .map(|server| server.first_step.clone())
    }
}

/// Finds what each launch of one runtime turns on: its groups, and the browser they drive.
pub(crate) struct NativeLaunch {
    kind: RuntimeKind,
    /// The groups the owner's settings turn on.
    pub(super) groups: Vec<ToolGroup>,
    /// The browser the browser tools attach to, when not the owner's own.
    choice: Option<BrowserChoice>,
    /// What the last `prepare` resolved, for the `start` that follows it, so a launch looks for
    /// the browser once.
    prepared: Mutex<Option<LaunchGroups>>,
}

impl NativeLaunch {
    pub(crate) fn new(kind: RuntimeKind, config: &HostConfig) -> NativeLaunch {
        NativeLaunch {
            kind,
            groups: config.settings.native_tools(kind).to_vec(),
            choice: config.browser.clone(),
            prepared: Mutex::new(None),
        }
    }

    /// Installs browser support when the browser tools are on and there is a browser for them:
    /// the chosen one, else a supported browser the owner has installed. Without one nothing is
    /// downloaded. A failure leaves the other groups and chat working: the launch then leaves
    /// the browser group out and logs why.
    pub(crate) async fn ensure(
        &self,
        installer: &Installer,
        progress: &ProgressSink,
    ) -> Result<()> {
        if !self.groups.contains(&ToolGroup::Browser) {
            return Ok(());
        }
        if self.choice.is_none() {
            detect(installer.host())?;
        }
        installer.ensure(servers_plan()?, progress).await?;
        Ok(())
    }

    /// [`launch_groups`] on a blocking thread: finding the owner's default browser runs a system
    /// tool.
    pub(crate) async fn resolve(
        &self,
        installer: &Installer,
        log: &LogSink,
    ) -> Result<LaunchGroups> {
        let (kind, groups, choice) = (self.kind, self.groups.clone(), self.choice.clone());
        let (installer, log) = (installer.clone(), log.clone());
        tokio::task::spawn_blocking(move || {
            launch_groups(kind, &groups, &installer, choice.as_ref(), &log)
        })
        .await
        .context("looking for the browser tools")
    }

    /// Keeps what `prepare` resolved for the next [`Self::for_start`].
    pub(crate) fn keep(&self, launch: LaunchGroups) {
        *self.prepared() = Some(launch);
    }

    /// What `prepare` kept, once; a start with nothing kept (a restart) resolves again.
    pub(crate) async fn for_start(
        &self,
        installer: &Installer,
        log: &LogSink,
    ) -> Result<LaunchGroups> {
        let kept = self.prepared().take();
        match kept {
            Some(launch) => Ok(launch),
            None => self.resolve(installer, log).await,
        }
    }

    fn prepared(&self) -> MutexGuard<'_, Option<LaunchGroups>> {
        (self.prepared.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// What `prepare` would resolve, without logging why.
    #[cfg(test)]
    pub(crate) fn now(&self, installer: &Installer) -> LaunchGroups {
        let (choice, log) = (self.choice.as_ref(), LogSink::discard());
        launch_groups(self.kind, &self.groups, installer, choice, &log)
    }
}

/// The groups one launch of `kind` activates, and the browser server when `browser` is among
/// them. When the server cannot be had (browser support not installed, no supported browser),
/// `browser` is left out and `log` says why; the other groups are unaffected.
pub(crate) fn launch_groups(
    kind: RuntimeKind,
    groups: &[ToolGroup],
    installer: &Installer,
    choice: Option<&BrowserChoice>,
    log: &LogSink,
) -> LaunchGroups {
    let all = |browser| LaunchGroups {
        groups: groups.to_vec(),
        browser,
    };
    if !groups.contains(&ToolGroup::Browser) {
        return all(None);
    }
    let resolved = servers_plan()
        .and_then(|plan| installer.locate(plan))
        .and_then(|installed| {
            let choice = match choice {
                Some(choice) => choice.clone(),
                None => detect(installer.host())?,
            };
            server(&choice, &installed)
        });
    match resolved {
        Ok(server) => all(Some(server)),
        Err(error) => {
            log.warn(
                kind.as_str(),
                format!("the browser tools are unavailable: {error:#}"),
            );
            LaunchGroups {
                groups: (groups.iter().copied())
                    .filter(|g| *g != ToolGroup::Browser)
                    .collect(),
                browser: None,
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture_server(installs: &Path) -> BrowserServer {
    let plan = servers_plan().unwrap();
    let installed = Installed::unchecked(plan, &plan.dir(installs)).unwrap();
    let choice = BrowserChoice {
        browser: CATALOG.preference[0],
        user_data_dir: installs.join(&CATALOG.placeholders.user_data_dir),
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
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ServerTemplate {
        leading_args: Vec<String>,
        trailing_args: Vec<String>,
        env: BTreeMap<String, String>,
        tools_prefix: String,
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
                (Some(browser), Ok(choice)) => {
                    assert_eq!(choice.browser, *browser, "{}", case.name);
                    assert_eq!(
                        choice.user_data_dir,
                        PathBuf::from(case.user_data_dir.as_deref().unwrap()),
                        "{}",
                        case.name
                    );
                }
                (None, Err(error)) => {
                    let text = format!("{error:#}");
                    for entry in CATALOG.browsers.values() {
                        assert!(text.contains(&entry.label), "{}: {text}", case.name);
                    }
                }
                (want, got) => panic!("{}: want {want:?}, got {got:?}", case.name),
            }
        }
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
            assert_eq!(server.tools_prefix, f.server.tools_prefix);
            assert_eq!(
                server.first_step.text,
                CATALOG.browsers[&case.browser].first_step
            );
            let marker = &CATALOG.servers[&server.name].unreachable[0];
            assert!(server.first_step.needed_for(&format!("Error: {marker}.")));
            assert!(!server.first_step.needed_for(&server.first_step.text));
        }
    }

    #[test]
    fn a_missing_install_leaves_the_browser_group_out() {
        let dir = tempfile::tempdir().unwrap();
        let installer = Installer::new(dir.path(), &crate::config::Settings::defaults());
        let groups = [ToolGroup::Files, ToolGroup::Browser];
        let (log, mut lines) = LogSink::channel();
        let launch = launch_groups(RuntimeKind::Pi, &groups, &installer, None, &log);
        assert_eq!(launch.groups, [ToolGroup::Files]);
        assert!(launch.browser.is_none());
        assert!(lines.try_recv().is_ok(), "says why the browser is left out");
        let launch = launch_groups(RuntimeKind::Pi, &[ToolGroup::Files], &installer, None, &log);
        assert_eq!(launch.groups, [ToolGroup::Files]);
        assert!(lines.try_recv().is_err());
    }

    /// A start after a prepare uses what the prepare found, and says why the browser is left
    /// out once; a start with nothing kept looks again.
    #[tokio::test]
    async fn a_launch_looks_for_the_browser_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = HostConfig::new("browser", dir.path());
        let installer = Installer::new(dir.path(), &config.settings);
        let native = NativeLaunch::new(RuntimeKind::Hermes, &config);
        let without: Vec<ToolGroup> = (native.groups.iter().copied())
            .filter(|g| *g != ToolGroup::Browser)
            .collect();
        let (log, mut lines) = LogSink::channel();
        native.keep(native.resolve(&installer, &log).await.unwrap());
        assert!(lines.try_recv().is_ok());
        let launch = native.for_start(&installer, &log).await.unwrap();
        assert_eq!(launch.groups, without);
        assert!(lines.try_recv().is_err(), "said once");
        let restart = native.for_start(&installer, &log).await.unwrap();
        assert_eq!(restart.groups, without);
        assert!(lines.try_recv().is_ok(), "a restart looks again");
    }
}
