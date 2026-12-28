//! The runtimes' native tool groups, EVY's hooks as the host packages them, and the environment a
//! command runs with.
//!
//! A hook is a small piece of code that runs *inside* a runtime and asks the host's permission
//! route (`tools::permissions`) before every tool call. The runtime does the work; the hook only
//! asks and obeys. It sends every call, whatever its group, and the engine refuses a tool of
//! a group that `native_tools` in `config/host.json` leaves out. A tool in no group is one EVY does
//! not know, which it asks me about at each call.
//!
//! A command runs as the owner, on the text the model wrote, so in Phase 1 it can still reach the
//! owner's files, the network, the runtime's profile and, on macOS, the runtime's environment (`ps
//! -E`). EVY's check of a command is information, not a boundary; isolating commands is Phase 2.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use evy_contracts::load;
use evy_contracts::notes::{NOTES, NOTES_JSON};
use evy_contracts::os::Os;
use evy_contracts::runtime_names::{RuntimeKind, ToolGroup};
use serde::Deserialize;

use crate::config::DataLayout;
use crate::deps::environment::HostEnvironment;
use crate::disk::{write_atomic_executable, write_atomic_private};
use crate::runtime::marks;

const PI_HOOK: &str = include_str!("../../../../runtimes/pi/evy-hook.ts");
/// Starts Pi for pi-acp with the owner's environment.
const PI_LAUNCHER: &str = include_str!("../../../../runtimes/pi/start-pi.sh");
const PI_NODE: &str = include_str!("../../../../runtimes/pi/node-for-pi.sh");
const HERMES_MANIFEST: &str = include_str!("../../../../runtimes/hermes/evy/plugin.yaml");
const HERMES_MODULE: &str = include_str!("../../../../runtimes/hermes/evy/__init__.py");
const PI_NOTES: &str = include_str!("../../../../runtimes/pi/evy-notes.ts");
const HERMES_NOTES: &str = include_str!("../../../../runtimes/hermes/evy/notes.py");
/// What both run for a step in the Notes app.
const NOTES_SCRIPT: &str = include_str!("../../../../runtimes/notes/notes.js");
const NATIVE_TOOLS_JSON: &str = include_str!("../../../../config/runtimes/native_tools.json");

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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HermesRules {
    /// `approvals.mode` the profile must keep.
    pub approvals_mode: String,
    /// `terminal.home_mode` the profile must keep: commands get the owner's real home.
    pub home_mode: String,
    /// The profile key of saved "always allow" command exceptions, emptied at every launch.
    pub allowlist_key: String,
    pub tools_env: ToolsEnv,
}

/// The variables of the profile's `.env` that hold this host start's tool server, which the
/// profile's config refers to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolsEnv {
    pub url: String,
    pub authorization: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserRules {
    /// The only tools of the browser's server a runtime shows the model, named the same in every
    /// runtime.
    tools: Vec<String>,
}

/// What a command's environment holds. Both runtimes run with the owner's `HOME` and this launch's
/// mark, which their commands inherit: Pi gets them from EVY's launcher
/// (`runtimes/pi/start-pi.sh`), and its `shellCommandPrefix` setting (`runtime::commands`) does the
/// rest. Hermes' commands also see `HERMES_*` and the runtime's `PATH`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandRules {
    /// The variables of the owner's home folder and search path.
    home: String,
    pub path: String,
    /// Prefixes of the variables of Pi and its MCP client, which a command does not see. The owner's variables of
    /// that name never reach Pi (the allow-list of `config/runtimes/environment.json`).
    pub pi_prefixes: Vec<String>,
    pi_setting: String,
    /// How EVY recognises what a command leaves running ([`marks::MarkPlace`]).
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
/// The sources are compiled into the host and written again at every launch; a hook that cannot be
/// written fails the launch. The route's address and a token for this launch alone travel in the
/// launch environment, and the hook takes both out of its own environment when it loads, so a
/// command does not inherit them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HookFiles {
    pi: PiHookFile,
    hermes: HermesPlugin,
    notes: NotesFiles,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PiHookFile {
    /// The extension's file name in `<data>/hooks/`.
    file: String,
    /// The one with the tools of the Notes app, beside it.
    notes: String,
}

/// What the tools of the Notes app read, beside each runtime's own part of them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesFiles {
    /// `config/contracts/notes.json`.
    contract: String,
    script: String,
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
    /// The module with the tools of the Notes app, which the first one loads on a Mac.
    notes: String,
    /// The longest `plugins.hook_callback_timeout` Hermes accepts, in seconds.
    max_hook_timeout_s: u64,
}

pub fn command_marks(layout: &DataLayout, kind: RuntimeKind) -> marks::MarkPlace {
    command_marks_in(&layout.runtime_dir(kind))
}

/// The mark of commands a runtime whose folder is `dir` runs.
pub(crate) fn command_marks_in(dir: &Path) -> marks::MarkPlace {
    let rules = &CATALOG.commands.mark;
    marks::MarkPlace {
        path: dir.join(&rules.file),
        variable: rules.variable.clone(),
    }
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    load(
        ("config/runtimes/native_tools.json", NATIVE_TOOLS_JSON),
        Catalog::validate,
    )
});

impl Catalog {
    fn validate(&self) -> Result<()> {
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
            }
        }
        ensure!(!self.browser.tools.is_empty(), "no browser tools");
        ensure!(
            self.hooks.hermes.max_hook_timeout_s > 0,
            "hooks.hermes.max_hook_timeout_s is zero"
        );
        // The names Pi's command prefix writes into shell text unquoted.
        let commands = &self.commands;
        for name in (commands.pi_prefixes.iter()).chain([&commands.path, &commands.mark.variable]) {
            ensure!(plain_name(name), "{name:?} is not a plain variable name");
        }
        Ok(())
    }

    fn check_browser_tools(&self, is_server_tool: impl Fn(&str) -> bool) -> Result<()> {
        for tool in self.groups.values().flat_map(BTreeMap::values).flatten() {
            ensure!(
                !is_server_tool(tool),
                "the built-in tool {tool} has a browser server's prefix"
            );
        }
        for tool in &self.browser.tools {
            ensure!(
                is_server_tool(tool),
                "{tool} is not a browser server's tool"
            );
        }
        Ok(())
    }
}

/// Fails unless the browser group's tools, and no built-in ones, belong to a browser server.
/// The browser's catalog names the servers, so it asks for this check.
pub(crate) fn check_browser_tools(is_server_tool: impl Fn(&str) -> bool) -> Result<()> {
    CATALOG.check_browser_tools(is_server_tool)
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

/// The browser group's tools by their server's own names: both runtimes put `prefix` before those.
pub(crate) fn server_tools(prefix: &str) -> Vec<String> {
    (CATALOG.browser.tools.iter())
        .filter_map(|tool| tool.strip_prefix(prefix).map(str::to_owned))
        .collect()
}

/// `groups` without the browser's, whose tools come from its server.
pub(crate) fn builtin_groups(groups: &[ToolGroup]) -> Vec<ToolGroup> {
    (groups.iter().copied())
        .filter(|g| *g != ToolGroup::Browser)
        .collect()
}

/// The runtime's own built-in tools `groups` turn on (Pi's `defaultTools`).
pub(crate) fn builtin_tools(kind: RuntimeKind, groups: &[ToolGroup]) -> Vec<String> {
    tools(kind, &builtin_groups(groups))
}

/// Hermes' toolsets for `groups` of built-in tools (the browser server is named on its own), and that
/// of the Notes app where `os` has one. Hermes hides the tools of a toolset its profile does not name.
pub(crate) fn hermes_toolsets(groups: &[ToolGroup], os: Os) -> Vec<String> {
    (groups.iter())
        .filter_map(|group| CATALOG.hermes_toolsets.get(group))
        .chain((os == NOTES.os).then_some(&NOTES.hermes_toolset))
        .cloned()
        .collect()
}

/// The tools of the Notes app, which both runtimes name the same. None where `os` has no such app.
/// They are in no group: macOS asks me whether EVY may use them.
pub(crate) fn notes_tools(os: Os) -> impl Iterator<Item = String> {
    (NOTES.tools.keys().filter(move |_| os == NOTES.os)).cloned()
}

/// The files the tools of the Notes app need beside `module`, with `source` in it.
fn notes_files(module: &'static str, source: &'static str) -> [(&'static str, &'static str); 3] {
    let files = &CATALOG.hooks.notes;
    [
        (module, source),
        (&files.contract, NOTES_JSON),
        (&files.script, NOTES_SCRIPT),
    ]
}

pub(crate) fn hermes() -> &'static HermesRules {
    &CATALOG.hermes
}

pub(crate) fn hermes_plugin() -> &'static str {
    &CATALOG.hooks.hermes.plugin
}

pub(crate) fn hermes_max_hook_timeout_s() -> u64 {
    CATALOG.hooks.hermes.max_hook_timeout_s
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

/// Writes EVY's Pi extension with the tools of the Notes app beside the hook and returns its path, for
/// `extensions` too: Pi shows the model every tool of an extension it loads. `None` where `os` has no
/// such app.
pub(crate) fn write_pi_notes(layout: &DataLayout, os: Os) -> Result<Option<PathBuf>> {
    if os != NOTES.os {
        return Ok(None);
    }
    let dir = layout.hooks_dir();
    crate::config::create_private_dir(&dir)?;
    let extension = &CATALOG.hooks.pi.notes;
    write_files(&dir, &notes_files(extension, PI_NOTES))?;
    Ok(Some(dir.join(extension)))
}

fn write_files(dir: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (name, source) in files {
        let path = dir.join(name);
        write_atomic_private(&path, source.as_bytes())
            .with_context(|| format!("writing EVY's {name} to {}", path.display()))?;
    }
    Ok(())
}

/// Writes EVY's Pi launcher to `path`, which pi-acp runs in place of `pi`, and to `node` what Pi's own
/// launcher then runs as Node.js.
pub(crate) fn write_pi_launcher(path: &Path, node: &Path) -> Result<()> {
    write_atomic_executable(node, PI_NODE.as_bytes())
        .and_then(|()| write_atomic_executable(path, PI_LAUNCHER.as_bytes()))
        .with_context(|| format!("writing EVY's Pi launcher to {}", path.display()))
}

/// Writes EVY's Hermes plugin into the plugin folder of the profile at `profile`, where Hermes
/// loads it from once `plugins.enabled` names it. On a Mac it has the tools of the Notes app too.
pub(crate) fn write_hermes_plugin(profile: &Path, os: Os) -> Result<PathBuf> {
    let plugin = &CATALOG.hooks.hermes;
    let dir = profile.join(&plugin.plugins_dir).join(&plugin.plugin);
    crate::config::create_private_dir(&dir)?;
    if os == NOTES.os {
        write_files(&dir, &notes_files(&plugin.notes, HERMES_NOTES))?;
    }
    let hook = [
        (&*plugin.manifest, HERMES_MANIFEST),
        (&*plugin.module, HERMES_MODULE),
    ];
    write_files(&dir, &hook)?;
    Ok(dir)
}

pub(crate) fn owner_home(host: &HostEnvironment) -> Option<PathBuf> {
    let home = PathBuf::from(host.get(&CATALOG.commands.home)?);
    home.is_absolute().then_some(home)
}

pub(crate) fn owner_path(host: &HostEnvironment) -> Option<String> {
    host.get(&CATALOG.commands.path)
        .filter(|path| !path.is_empty())
}

pub(crate) fn commands() -> &'static CommandRules {
    &CATALOG.commands
}

pub(crate) fn pi_command_setting() -> &'static str {
    &CATALOG.commands.pi_setting
}

/// Whether a shell can take `name` as a variable's name, with nothing to quote.
fn plain_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::config::Settings;
    use crate::runtime::browser::is_server_tool;
    use crate::runtime::endpoints::HookEndpoint;
    use evy_contracts::PREFLIGHT;

    fn layout() -> (tempfile::TempDir, DataLayout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        (dir, layout)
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
            let twice = [ToolGroup::Browser, ToolGroup::Shell, ToolGroup::Shell];
            assert!(settings.clone().with_native_tools(kind, &twice).is_err());
            let only = settings
                .clone()
                .with_native_tools(kind, &[ToolGroup::Browser])
                .unwrap();
            assert_eq!(only.native_tools(kind), [ToolGroup::Browser], "{kind}");
        }
    }

    #[test]
    fn the_browser_cannot_be_turned_off() {
        let settings = Settings::defaults();
        for kind in RuntimeKind::ALL {
            for groups in [&[][..], &[ToolGroup::Files, ToolGroup::Shell]] {
                let error = settings
                    .clone()
                    .with_native_tools(kind, groups)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("config/host.json"), "{error}");
                assert!(error.contains(&format!("native_tools.{kind}")), "{error}");
                assert!(!error.contains("EVY_"), "no context hint: {error}");
            }
            assert!(settings.clone().without_runtime(kind).validate().is_err());
        }
    }

    #[test]
    fn an_owner_without_an_absolute_home_or_a_search_path_has_none() {
        let host = |vars: &[(&str, &str)]| {
            HostEnvironment::from_vars(vars.iter().map(|(k, v)| (k.into(), v.into())))
        };
        let owner = host(&[("HOME", "/owner"), ("PATH", "/owner/bin")]);
        assert_eq!(owner_home(&owner), Some(PathBuf::from("/owner")));
        assert_eq!(owner_path(&owner).as_deref(), Some("/owner/bin"));
        for vars in [&[][..], &[("HOME", "relative"), ("PATH", "")]] {
            assert_eq!(owner_home(&host(vars)), None);
            assert_eq!(owner_path(&host(vars)), None);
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
        let plugin = write_hermes_plugin(&profile, Os::Linux).unwrap();
        assert!(plugin.ends_with(hermes_plugin()));
        let hooks = &CATALOG.hooks.hermes;
        std::fs::remove_file(plugin.join(&hooks.module)).unwrap();
        write_hermes_plugin(&profile, Os::Linux).unwrap();
        for (name, source) in [
            (&hooks.manifest, HERMES_MANIFEST),
            (&hooks.module, HERMES_MODULE),
        ] {
            assert_eq!(std::fs::read_to_string(plugin.join(name)).unwrap(), source);
        }
    }

    /// Everything both runtimes need for the tools of the Notes app, and on Linux nothing at all.
    #[test]
    fn the_tools_of_the_notes_app_are_written_on_a_mac_alone() {
        let (_dir, layout) = layout();
        let profile = layout.hermes_data().join("profile");
        let (pi, hermes) = (&CATALOG.hooks.pi.notes, &CATALOG.hooks.hermes.notes);

        assert_eq!(write_pi_notes(&layout, Os::Linux).unwrap(), None);
        let plugin = write_hermes_plugin(&profile, Os::Linux).unwrap();
        assert!(!layout.hooks_dir().join(pi).exists());
        assert!(!plugin.join(hermes).exists());
        assert_eq!(notes_tools(Os::Linux).count(), 0);
        assert_eq!(
            hermes_toolsets(&[ToolGroup::Files], Os::Linux),
            [CATALOG.hermes_toolsets[&ToolGroup::Files].clone()]
        );

        let extension = write_pi_notes(&layout, Os::Macos).unwrap().unwrap();
        assert_eq!(extension, layout.hooks_dir().join(pi));
        write_hermes_plugin(&profile, Os::Macos).unwrap();
        for (dir, module, source) in [
            (layout.hooks_dir(), pi, PI_NOTES),
            (plugin, hermes, HERMES_NOTES),
        ] {
            for (name, source) in notes_files(module, source) {
                assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), source);
            }
        }
        assert!(notes_tools(Os::Macos).eq(NOTES.tools.keys().cloned()));
        assert!(hermes_toolsets(&[], Os::Macos).contains(&NOTES.hermes_toolset));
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
            (&hooks.hermes.notes, HERMES_NOTES),
        ] {
            assert_eq!(std::fs::read_to_string(plugin.join(name)).unwrap(), source);
        }
        // The extension and the module read the other two by these names.
        let contracts = repo.join("../config/contracts");
        for (path, source) in [
            (repo.join("pi").join(&hooks.pi.notes), PI_NOTES),
            (repo.join("notes").join(&hooks.notes.script), NOTES_SCRIPT),
            (contracts.join(&hooks.notes.contract), NOTES_JSON),
        ] {
            assert_eq!(std::fs::read_to_string(path).unwrap(), source);
        }
    }

    #[test]
    fn the_browser_group_names_only_the_servers_tools() {
        for kind in RuntimeKind::ALL {
            let browser = tools(kind, &[ToolGroup::Browser]);
            assert!(!browser.is_empty());
            assert!(browser.iter().all(|tool| is_server_tool(tool)), "{kind}");
            assert!(builtin_tools(kind, &[ToolGroup::Browser]).is_empty());
            assert_eq!(
                builtin_tools(kind, &[ToolGroup::Files, ToolGroup::Browser]),
                tools(kind, &[ToolGroup::Files])
            );
        }
        assert!(hermes_toolsets(&[ToolGroup::Browser], Os::Linux).is_empty());
    }

    #[test]
    fn the_catalog_keeps_browser_and_builtin_tools_apart() {
        let catalog: Value = serde_json::from_str(NATIVE_TOOLS_JSON).unwrap();
        let load = |catalog: &Value| {
            serde_json::from_value::<Catalog>(catalog.clone())
                .unwrap()
                .check_browser_tools(is_server_tool)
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
    fn a_command_variable_that_is_not_a_plain_name_is_refused() {
        let catalog: Value = serde_json::from_str(NATIVE_TOOLS_JSON).unwrap();
        let name = "A;rm -rf /";
        for at in [
            "/commands/pi_prefixes/0",
            "/commands/path",
            "/commands/mark/variable",
        ] {
            let mut catalog = catalog.clone();
            *catalog.pointer_mut(at).unwrap() = name.into();
            let error = serde_json::from_value::<Catalog>(catalog)
                .unwrap()
                .validate()
                .unwrap_err()
                .to_string();
            assert!(error.contains(name), "{at}: {error}");
        }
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
