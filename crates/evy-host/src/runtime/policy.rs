//! The runtimes' native tool groups, EVY's hooks as the host packages them, and the environment
//! a command runs with.
//!
//! **Hooks.** A hook is a small piece of code that runs *inside* a runtime and asks the host's
//! permission route (`tools::permissions`) before every tool call: Pi's is an extension
//! (`runtimes/pi/evy-hook.ts`), Hermes' a plugin (`runtimes/hermes/evy/`). The runtime does the
//! work; the hook only asks and obeys. The sources are compiled into the host and written again
//! at every launch: Pi's to `<data>/hooks/`, named in its settings; Hermes' into its profile's
//! plugin folder, enabled in its config. A hook that cannot be written fails the launch, and a
//! hook that does not load never attaches, so the engine sends it no prompt. Nothing is sealed
//! or compared by digest: what is on disk at launch is EVY's copy.
//!
//! **Credential.** The route's address and a token for this launch alone travel in the launch
//! environment (`EVY_HOOK_URL`, `EVY_HOOK_TOKEN`, from `config/contracts/preflight.json`). The
//! hook takes the token out of its own environment when it loads, so a command does not inherit
//! it. A command runs as the owner, so in Phase 1 it can still reach the owner's files, the
//! network, the runtime's profile and, on macOS, the runtime's environment (`ps -E`). EVY's check
//! of a command is information, not a boundary; isolating commands is Phase 2.
//!
//! **Groups.** `native_tools` in `config/host.json` lists the groups each runtime may use, packaged
//! with `files`, `shell` and `browser` for both. `browser` is the owner's own browser, through the
//! browser's own MCP server ([`super::browser`]); without a supported browser or its server the
//! launch leaves it out and the other groups stay. The hook sends every call, whatever its group;
//! the engine refuses a tool no enabled group lists.
//!
//! **Commands.** A command runs as the owner, in the workspace: the engine puts a prefix before
//! an allowed command (`runtime::commands`) that sets the owner's own `commands.owner_variables`
//! (`HOME`, `PATH`) from the host's environment, removes the runtime's own launch variables and
//! the hook's (`CommandEnvironment`), and sets this launch's command mark (`commands.mark`): with
//! the mark file the command's shell holds open, it lets the runtime's stop end what a command
//! left running ([`process::MarkPlace`]). Pi's own `HOME` stays in EVY's data folder.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::DataLayout;
use crate::contracts::PREFLIGHT;
use crate::runtime::install::HostEnvironment;
use crate::runtime::process::{self, CommandMark};
use crate::runtime::{RuntimeKind, write_atomic_private};

const PI_HOOK: &str = include_str!("../../../../runtimes/pi/evy-hook.ts");
const HERMES_MANIFEST: &str = include_str!("../../../../runtimes/hermes/evy/plugin.yaml");
const HERMES_MODULE: &str = include_str!("../../../../runtimes/hermes/evy/__init__.py");
const NATIVE_TOOLS_JSON: &str = include_str!("../../../../config/runtimes/native_tools.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolGroup {
    /// Read, write, edit and search files in the workspace.
    Files,
    Shell,
    /// Drive the owner's own browser.
    Browser,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    /// Each group's built-in tools, by runtime. The browser group is [`BrowserRules::tools`].
    groups: BTreeMap<ToolGroup, BTreeMap<RuntimeKind, Vec<String>>>,
    commands: CommandRules,
    /// Hermes' toolset for each group of built-in tools (`platform_toolsets.acp`).
    hermes_toolsets: BTreeMap<ToolGroup, String>,
    browser: BrowserRules,
    hermes: HermesRules,
    hooks: HookFiles,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HermesRules {
    /// The path a tool uses when the call names none.
    path_defaults: BTreeMap<String, String>,
    /// Arguments that reach past the one path EVY checks: a call that sets one is refused.
    refused_arguments: BTreeMap<String, Vec<String>>,
    /// `approvals.mode` the profile must keep.
    approvals_mode: String,
    /// The profile key of saved "always allow" command exceptions, emptied on every render.
    allowlist_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRules {
    /// The browser group's tools: the browser server's, named the same in every runtime.
    tools: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandRules {
    /// Variables a command takes from the owner's environment, not the runtime's.
    owner_variables: Vec<String>,
    /// The one of them that is the owner's home: where Hermes' file tools expand `~`.
    home: String,
    /// Prefixes of each runtime's own variables, which a command does not see. The owner's
    /// variables of that name never reach the runtime (the toolchain's allow-list).
    runtime_prefixes: BTreeMap<RuntimeKind, Vec<String>>,
    /// How EVY recognises what a command leaves running ([`process::MarkPlace`]).
    mark: MarkRules,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkRules {
    /// The one variable EVY adds to a command's environment.
    variable: String,
    /// The mark file's name in the runtime's folder, next to its process record.
    file: String,
}

/// Where each hook is written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HookFiles {
    pi: PiHookFile,
    hermes: HermesPlugin,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PiHookFile {
    /// The extension's file name in `<data>/hooks/`.
    file: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HermesPlugin {
    /// Below the profile: where Hermes looks for plugins.
    plugins_dir: String,
    /// The plugin's folder name and the name `plugins.enabled` lists.
    plugin: String,
    /// The manifest and the module Hermes loads from the plugin's folder.
    manifest: String,
    module: String,
    /// The longest `plugins.hook_callback_timeout` Hermes accepts, in seconds.
    max_hook_timeout_s: u64,
}

/// The path a Hermes file tool uses when the call names none.
pub(crate) fn hermes_path_default(tool: &str) -> Option<&'static str> {
    CATALOG.hermes.path_defaults.get(tool).map(String::as_str)
}

/// The arguments of a Hermes tool that reach past the one path EVY checks.
pub(crate) fn hermes_refused_arguments(tool: &str) -> &'static [String] {
    (CATALOG.hermes.refused_arguments.get(tool)).map_or(&[], Vec::as_slice)
}

pub fn command_marks(layout: &DataLayout, kind: RuntimeKind) -> process::MarkPlace {
    command_marks_in(&layout.runtime_dir(kind))
}

/// The mark of commands a runtime whose folder is `dir` runs.
pub(crate) fn command_marks_in(dir: &Path) -> process::MarkPlace {
    let rules = &CATALOG.commands.mark;
    process::MarkPlace {
        path: dir.join(&rules.file),
        variable: rules.variable.clone(),
    }
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let catalog: Catalog = serde_json::from_str(NATIVE_TOOLS_JSON)
        .unwrap_or_else(|e| panic!("config/runtimes/native_tools.json: {e}"));
    catalog
        .validate()
        .unwrap_or_else(|e| panic!("config/runtimes/native_tools.json: {e:#}"));
    catalog
});

impl Catalog {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.commands.owner_variables.contains(&self.commands.home),
            "the owner's home is one of the owner's variables"
        );
        ensure!(
            !self.groups.contains_key(&ToolGroup::Browser),
            "the browser group's tools belong in browser.tools"
        );
        for (group, runtimes) in &self.groups {
            ensure!(
                self.hermes_toolsets.contains_key(group),
                "{group:?} has no Hermes toolset"
            );
            for kind in RuntimeKind::ALL {
                let tools = runtimes
                    .get(&kind)
                    .with_context(|| format!("{group:?} lists no {kind:?} tools"))?;
                ensure!(!tools.is_empty(), "{group:?} lists no {kind:?} tools");
                ensure!(
                    !tools.iter().any(|tool| is_browser_tool(tool)),
                    "a built-in tool has a browser server's prefix"
                );
            }
        }
        ensure!(!self.browser.tools.is_empty(), "no browser tools");
        for tool in &self.browser.tools {
            ensure!(
                is_browser_tool(tool),
                "{tool} is not a browser server's tool"
            );
        }
        ensure!(
            self.hooks.hermes.max_hook_timeout_s > 0,
            "hooks.hermes.max_hook_timeout_s is zero"
        );
        Ok(())
    }
}

fn is_browser_tool(tool: &str) -> bool {
    super::browser::tools_prefixes().any(|prefix| tool.starts_with(prefix))
}

pub(crate) fn check_groups(kind: RuntimeKind, groups: &[ToolGroup]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for group in groups {
        ensure!(
            seen.insert(group),
            "native_tools.{kind}: {group:?} is listed twice"
        );
    }
    Ok(())
}

/// The native tools `groups` enable in `kind`, in catalog order.
pub fn tools(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    let mut out = Vec::new();
    for group in groups {
        let group_tools = match group {
            ToolGroup::Browser => &CATALOG.browser.tools,
            _ => &CATALOG.groups[group][&kind],
        };
        for tool in group_tools {
            if !out.contains(tool) {
                out.push(tool.clone());
            }
        }
    }
    out
}

/// The runtime's own built-in tools `groups` turn on (Pi's `defaultTools`): the browser group's
/// come from its server.
pub(crate) fn builtin_tools(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    let builtin: Vec<ToolGroup> = (groups.iter().copied())
        .filter(|g| *g != ToolGroup::Browser)
        .collect();
    tools(kind, &builtin)
}

/// Hermes' toolsets for `groups` of built-in tools (the browser server is named on its own).
pub(crate) fn hermes_toolsets(groups: &[ToolGroup]) -> Vec<String> {
    groups
        .iter()
        .filter_map(|group| CATALOG.hermes_toolsets.get(group).cloned())
        .collect()
}

pub(crate) fn hermes_approvals_mode() -> &'static str {
    &CATALOG.hermes.approvals_mode
}

pub(crate) fn hermes_allowlist_key() -> &'static str {
    &CATALOG.hermes.allowlist_key
}

/// The name of EVY's Hermes plugin, as `plugins.enabled` lists it.
pub(crate) fn hermes_plugin() -> &'static str {
    &CATALOG.hooks.hermes.plugin
}

/// The longest hook timeout Hermes accepts, in seconds.
pub(crate) fn hermes_max_hook_timeout_s() -> u64 {
    CATALOG.hooks.hermes.max_hook_timeout_s
}

/// Where a launch's hook asks, with this launch's token.
#[derive(Clone, PartialEq, Eq)]
pub struct HookEndpoint {
    url: String,
    token: String,
}

impl HookEndpoint {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        HookEndpoint {
            url: url.into(),
            token: token.into(),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// `EVY_HOOK_URL` and `EVY_HOOK_TOKEN` for the launch environment.
    pub(crate) fn env(&self) -> [(String, String); 2] {
        let names = &PREFLIGHT.environment;
        [
            (names.url.clone(), self.url.clone()),
            (names.token.clone(), self.token.clone()),
        ]
    }

    /// [`Self::env`] of `hook`, if any, as a launch's environment takes it.
    pub(crate) fn launch_env(
        hook: Option<&Self>,
    ) -> impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)> {
        (hook.into_iter())
            .flat_map(HookEndpoint::env)
            .map(|(name, value)| (name.into(), value.into()))
    }

    #[cfg(test)]
    pub(crate) fn authorization(&self) -> String {
        format!("{} {}", PREFLIGHT.authorization_scheme, self.token)
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::from_fixture("current")
    }

    #[cfg(test)]
    pub(crate) fn rotated_fixture() -> Self {
        Self::from_fixture("rotated")
    }

    #[cfg(test)]
    fn from_fixture(which: &str) -> Self {
        let f: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        let f = &f["permissions"];
        Self::new(
            f["url"].as_str().expect("fixture url"),
            f["tokens"][which].as_str().expect("fixture token"),
        )
    }
}

impl fmt::Debug for HookEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEndpoint")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Writes EVY's Pi extension to `<data>/hooks/` and returns its path, for `extensions` in Pi's
/// settings.
pub(crate) fn write_pi_hook(layout: &DataLayout) -> Result<PathBuf> {
    let dir = layout.hooks_dir();
    crate::config::create_private_dir(&dir)?;
    let path = dir.join(&CATALOG.hooks.pi.file);
    write_atomic_private(&path, PI_HOOK.as_bytes())
        .with_context(|| format!("writing EVY's Pi hook to {}", path.display()))?;
    Ok(path)
}

/// Writes EVY's Hermes plugin into the plugin folder of the profile at `profile`, where Hermes
/// loads it from once `plugins.enabled` names it.
pub(crate) fn write_hermes_plugin(profile: &Path) -> Result<PathBuf> {
    let plugin = &CATALOG.hooks.hermes;
    let dir = profile.join(&plugin.plugins_dir).join(&plugin.plugin);
    crate::config::create_private_dir(&dir)?;
    for (name, source) in [
        (&plugin.manifest, HERMES_MANIFEST),
        (&plugin.module, HERMES_MODULE),
    ] {
        let path = dir.join(name);
        write_atomic_private(&path, source.as_bytes())
            .with_context(|| format!("writing EVY's Hermes hook to {}", path.display()))?;
    }
    Ok(dir)
}

/// The owner's home in `host`, when it has an absolute one: where Hermes' file tools expand `~`.
pub(crate) fn owner_home(host: &HostEnvironment) -> Option<PathBuf> {
    let home = PathBuf::from(host.get(&CATALOG.commands.home)?);
    home.is_absolute().then_some(home)
}

/// The environment a command runs with: the owner's, not the runtime's. The prefix applies it
/// on top of the runtime's own environment, which is the toolchain's allow-list plus the launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct CommandEnvironment {
    /// The owner's own value of each of `commands.owner_variables` the host has.
    pub set: BTreeMap<String, String>,
    /// The runtime's own variables, which a command does not see.
    pub unset: Vec<String>,
    /// Prefixes of the runtime's own variables, which a command does not see either.
    pub unset_prefixes: Vec<String>,
    /// This launch's mark, which every command and what it starts carries: the runtime's stop
    /// ends what a command left running by it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<CommandMark>,
}

impl CommandEnvironment {
    pub fn marked(mut self, mark: CommandMark) -> CommandEnvironment {
        self.mark = Some(mark);
        self
    }

    /// The owner's `HOME` and `PATH` from `host`, without `launched` (the runtime's own launch
    /// variables) or the hook's. Where the host has no value of its own, the runtime's stays.
    pub fn owner<'a>(
        kind: RuntimeKind,
        host: &HostEnvironment,
        launched: impl IntoIterator<Item = &'a String>,
    ) -> CommandEnvironment {
        let set: BTreeMap<String, String> = CATALOG
            .commands
            .owner_variables
            .iter()
            .filter_map(|name| host.get(name).map(|value| (name.clone(), value)))
            .collect();
        let hook = &PREFLIGHT.environment;
        let unset: BTreeSet<String> = launched
            .into_iter()
            .chain([&hook.url, &hook.token])
            .filter(|name| !CATALOG.commands.owner_variables.contains(name))
            .cloned()
            .collect();
        CommandEnvironment {
            set,
            unset: unset.into_iter().collect(),
            unset_prefixes: CATALOG
                .commands
                .runtime_prefixes
                .get(&kind)
                .cloned()
                .unwrap_or_default(),
            mark: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::config::Settings;

    fn layout() -> (tempfile::TempDir, DataLayout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        (dir, layout)
    }

    #[test]
    fn the_catalog_loads() {
        for kind in RuntimeKind::ALL {
            assert!(!tools(kind, &[ToolGroup::Files]).is_empty());
            assert!(tools(kind, &[]).is_empty());
        }
    }

    #[test]
    fn files_the_shell_and_the_browser_are_on_by_default() {
        let settings = Settings::defaults();
        for kind in RuntimeKind::ALL {
            assert_eq!(
                settings.native_tools(kind),
                [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser],
                "{kind}"
            );
            let without = settings.clone().without_tool_group(ToolGroup::Browser);
            assert_eq!(
                without.native_tools(kind),
                [ToolGroup::Files, ToolGroup::Shell],
                "{kind}"
            );
            let off = settings.clone().with_native_tools(kind, &[]).unwrap();
            assert!(off.native_tools(kind).is_empty(), "{kind}");
            assert!(
                settings
                    .clone()
                    .with_native_tools(kind, &[ToolGroup::Shell, ToolGroup::Shell])
                    .is_err()
            );
            let shell = settings
                .clone()
                .with_native_tools(kind, &[ToolGroup::Shell])
                .unwrap();
            assert_eq!(shell.native_tools(kind), [ToolGroup::Shell], "{kind}");
        }
    }

    #[test]
    fn a_command_runs_with_the_owners_home_and_path_without_the_hooks_variables() {
        let host = HostEnvironment::from_vars(
            [("HOME", "/owner"), ("PATH", "/owner/bin"), ("LANG", "C")]
                .map(|(k, v)| (k.into(), v.into())),
        );
        let launched = ["HOME".to_owned(), "RUNTIME_DIR".to_owned()];
        let commands = CommandEnvironment::owner(RuntimeKind::Pi, &host, &launched);
        let owner = &CATALOG.commands.owner_variables;
        assert_eq!(
            commands.set.keys().collect::<Vec<_>>(),
            owner.iter().collect::<Vec<_>>()
        );
        assert_eq!(commands.set[&owner[0]], host.get(&owner[0]).unwrap());
        assert!(commands.unset.contains(&launched[1]));
        assert!(commands.unset.contains(&PREFLIGHT.environment.url));
        assert!(commands.unset.contains(&PREFLIGHT.environment.token));
        assert!(
            !commands
                .unset
                .iter()
                .any(|name| commands.set.contains_key(name))
        );
        // A host without them sets nothing; the runtime's own value stays.
        let bare = CommandEnvironment::owner(
            RuntimeKind::Hermes,
            &HostEnvironment::from_vars([]),
            &launched,
        );
        assert!(bare.set.is_empty());
        assert!(!bare.unset.contains(&launched[0]));
        for kind in RuntimeKind::ALL {
            assert!(
                !CommandEnvironment::owner(kind, &host, &launched)
                    .unset_prefixes
                    .is_empty(),
                "{kind}"
            );
        }
    }

    #[test]
    fn the_mark_is_none_of_the_owners_or_the_runtimes_variables() {
        let (_dir, layout) = layout();
        let rules = &CATALOG.commands;
        for kind in RuntimeKind::ALL {
            let place = command_marks(&layout, kind);
            assert_eq!(
                place.path.parent(),
                Some(layout.runtime_dir(kind).as_path())
            );
            assert!(!rules.owner_variables.contains(&place.variable));
            assert!(
                !(rules.runtime_prefixes.values().flatten())
                    .any(|prefix| place.variable.starts_with(prefix.as_str()))
            );
        }
    }

    #[test]
    fn the_hooks_are_written_from_the_packaged_sources_at_every_launch() {
        let (_dir, layout) = layout();
        let pi = write_pi_hook(&layout).unwrap();
        assert!(pi.starts_with(layout.hooks_dir()));
        assert_eq!(std::fs::read_to_string(&pi).unwrap(), PI_HOOK);
        // An edited copy is replaced by the next launch.
        std::fs::write(&pi, "export default function () {}\n").unwrap();
        assert_eq!(write_pi_hook(&layout).unwrap(), pi);
        assert_eq!(std::fs::read_to_string(&pi).unwrap(), PI_HOOK);
        for mount in layout.runtime_folders() {
            assert!(!pi.starts_with(&mount), "{}", mount.display());
        }

        let profile = layout.hermes_data().join("profile");
        let plugin = write_hermes_plugin(&profile).unwrap();
        assert!(plugin.ends_with(hermes_plugin()));
        let hooks = &CATALOG.hooks.hermes;
        std::fs::remove_file(plugin.join(&hooks.module)).unwrap();
        write_hermes_plugin(&profile).unwrap();
        for (name, source) in [
            (&hooks.manifest, HERMES_MANIFEST),
            (&hooks.module, HERMES_MODULE),
        ] {
            assert_eq!(std::fs::read_to_string(plugin.join(name)).unwrap(), source);
        }
    }

    /// A hook that cannot be written fails the launch: here its folder is a file.
    #[test]
    fn a_hook_that_cannot_be_written_is_an_error() {
        let (_dir, layout) = layout();
        std::fs::write(layout.hooks_dir(), "").unwrap();
        assert!(write_pi_hook(&layout).is_err());
        let profile = layout.hermes_data().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join(&CATALOG.hooks.hermes.plugins_dir), "").unwrap();
        assert!(write_hermes_plugin(&profile).is_err());
    }

    /// The names the host writes the hooks under are the sources' own: Hermes loads a plugin's
    /// manifest and module by these names.
    #[test]
    fn the_hook_files_keep_their_source_names() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtimes");
        let hooks = &CATALOG.hooks;
        assert_eq!(
            std::fs::read_to_string(repo.join("pi").join(&hooks.pi.file)).unwrap(),
            PI_HOOK
        );
        let plugin = repo.join("hermes").join(&hooks.hermes.plugin);
        for (name, source) in [
            (&hooks.hermes.manifest, HERMES_MANIFEST),
            (&hooks.hermes.module, HERMES_MODULE),
        ] {
            assert_eq!(std::fs::read_to_string(plugin.join(name)).unwrap(), source);
        }
    }

    #[test]
    fn the_browser_group_names_only_the_servers_tools() {
        for kind in RuntimeKind::ALL {
            let browser = tools(kind, &[ToolGroup::Browser]);
            assert!(!browser.is_empty());
            assert!(browser.iter().all(|tool| is_browser_tool(tool)), "{kind}");
            assert!(builtin_tools(kind, &[ToolGroup::Browser]).is_empty());
            assert_eq!(
                builtin_tools(kind, &[ToolGroup::Files, ToolGroup::Browser]),
                tools(kind, &[ToolGroup::Files])
            );
        }
        assert!(hermes_toolsets(&[ToolGroup::Browser]).is_empty());
    }

    #[test]
    fn the_catalog_keeps_browser_and_builtin_tools_apart() {
        let catalog: Value = serde_json::from_str(NATIVE_TOOLS_JSON).unwrap();
        let load = |catalog: &Value| {
            serde_json::from_value::<Catalog>(catalog.clone())
                .unwrap()
                .validate()
        };
        load(&catalog).unwrap();
        let builtin = catalog["groups"]["files"]["pi"][0].clone();
        let browser = catalog["browser"]["tools"][0].clone();
        let mut renamed = catalog.clone();
        renamed["browser"]["tools"][0] = builtin;
        assert!(load(&renamed).is_err());
        let mut mixed = catalog;
        mixed["groups"]["files"]["pi"]
            .as_array_mut()
            .unwrap()
            .push(browser);
        assert!(load(&mixed).is_err());
    }

    #[test]
    fn the_endpoint_debug_hides_the_credential() {
        let endpoint = HookEndpoint::fixture();
        assert!(!format!("{endpoint:?}").contains(endpoint.token()));
        let env = endpoint.env();
        assert_eq!(
            env[0],
            (PREFLIGHT.environment.url.clone(), endpoint.url().to_owned())
        );
        assert_eq!(
            env[1],
            (
                PREFLIGHT.environment.token.clone(),
                endpoint.token().to_owned()
            )
        );
    }
}
