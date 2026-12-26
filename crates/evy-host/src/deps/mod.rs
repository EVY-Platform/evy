//! The tools EVY installs and what each is for. `config/dependencies.json` names the tool of each
//! purpose, and for each tool how it is installed; [`Registry`] is that file, checked. What a tool
//! consists of is in its spec, which its provider reads.

pub(crate) mod app_install;
pub(crate) mod command;
mod download;
pub(crate) mod elevate;
pub mod environment;
#[cfg(feature = "test-support")]
pub mod fake;
pub(crate) mod installs;
pub mod manager;
pub mod progress;
pub mod provider;
pub(crate) mod system;
pub mod toolset;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result, anyhow, ensure};
use evy_contracts::os::{Os, PerOs};
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

use crate::config::HostConfig;
use crate::config::environment::names_a_program;
use environment::HostEnvironment;
pub use installs::InstallHolds;
use installs::InstallLock;
use system::{Build, Place, SystemSpec, SystemTool};

const DEPENDENCIES_JSON: &str = include_str!("../../../../config/dependencies.json");

/// The spec files a tool may name.
const SPECS: [(&str, &str); 7] = [
    (
        "config/install/ollama.json",
        include_str!("../../../../config/install/ollama.json"),
    ),
    // WORKAROUND(docs/upstream/pi-installer-installs-node.md): Pi's installer installs Node.js only
    // when it can ask on a terminal, so EVY installs it first.
    (
        "config/install/node.json",
        include_str!("../../../../config/install/node.json"),
    ),
    (
        "config/install/pi.json",
        include_str!("../../../../config/install/pi.json"),
    ),
    (
        "config/install/pi-acp.json",
        include_str!("../../../../config/install/pi-acp.json"),
    ),
    // WORKAROUND(docs/upstream/hermes-installer-shell-files.md): Hermes' installer cannot be told to
    // leave the shell's files alone, so it runs as it is and may add its `PATH` line to them.
    (
        "config/install/hermes.json",
        include_str!("../../../../config/install/hermes.json"),
    ),
    (
        "config/install/chrome-devtools-mcp.json",
        include_str!("../../../../config/install/chrome-devtools-mcp.json"),
    ),
    (
        "config/install/catboost.json",
        include_str!("../../../../config/install/catboost.json"),
    ),
];

evy_contracts::wire_enum! {
    /// Something EVY needs a tool for.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub enum Purpose {
        /// The server that runs the model on this computer.
        ModelServer => "model_server",
        /// One tool per [`RuntimeKind`], under its wire name. I choose which one runs, in the app.
        AgentRuntime => "agent_runtime",
        /// The server through which the runtimes drive my browser.
        BrowserTools => "browser_tools",
        /// The native library that scores each step of an agent.
        StepChecker => "step_checker",
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependencies {
    /// The file a host locks while it runs an official installer. `{home}` is the owner's home.
    lock: PerOs<String>,
    /// The folder of the versions that updates replaced, for as long as the new ones are not judged.
    /// My hosts share it as they do the programs.
    kept: PerOs<String>,
    purposes: BTreeMap<Purpose, Choice>,
    /// The tool that runs as each runtime.
    runtimes: BTreeMap<RuntimeKind, String>,
    tools: BTreeMap<String, ToolEntry>,
}

/// The tools that can fill a purpose.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    /// The one that does. `None`: it is chosen in the app.
    #[serde(rename = "use")]
    chosen: Option<String>,
    options: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolEntry {
    /// The name messages use.
    label: String,
    #[serde(rename = "provider")]
    _provider: ProviderKind,
    /// One of [`SPECS`].
    spec: String,
    /// The tools it runs with: they are there before it is looked for.
    #[serde(default)]
    needs: Vec<String>,
    /// The variable with which I name its program.
    named_by: Option<String>,
}

/// Who installs a tool, and so what its spec holds.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProviderKind {
    /// The tool's official installer, in its official place ([`system`]).
    System,
}

#[derive(Debug)]
struct Tool {
    label: String,
    /// The text of its spec file.
    text: &'static str,
    spec: Arc<SystemSpec>,
    needs: Vec<String>,
    named_by: Option<String>,
}

/// `config/dependencies.json` for this machine.
#[derive(Debug)]
pub struct Registry {
    lock: PerOs<String>,
    kept: PerOs<String>,
    purposes: BTreeMap<Purpose, Choice>,
    runtimes: BTreeMap<RuntimeKind, String>,
    tools: BTreeMap<String, Tool>,
}

static REGISTRY: LazyLock<std::result::Result<Registry, String>> = LazyLock::new(|| {
    Registry::new(DEPENDENCIES_JSON).map_err(|e| format!("config/dependencies.json: {e:#}"))
});

/// The packaged registry. The engine reads it before it starts anything, so a tool that is not
/// listed or cannot be installed on this machine stops the start.
pub fn registry() -> Result<&'static Registry> {
    REGISTRY.as_ref().map_err(|e| anyhow!("{e}"))
}

impl Registry {
    fn new(text: &str) -> Result<Registry> {
        let Dependencies {
            lock,
            kept,
            purposes,
            runtimes,
            tools,
        } = serde_json::from_str(text)?;
        let tools = (tools.into_iter())
            .map(|(name, entry)| Ok((name.clone(), Tool::new(&name, entry)?)))
            .collect::<Result<_>>()?;
        let registry = Registry {
            lock,
            kept,
            purposes,
            runtimes,
            tools,
        };
        registry.validate()?;
        Ok(registry)
    }

    fn validate(&self) -> Result<()> {
        for name in self.tools.keys() {
            self.needed_first(name)?;
        }
        for purpose in Purpose::ALL {
            let name = purpose.as_str();
            let Choice { chosen, options } = (self.purposes.get(&purpose))
                .with_context(|| format!("nothing is listed for {name}"))?;
            for tool in options {
                self.tool(tool)
                    .with_context(|| format!("the options of {name}"))?;
            }
            if let Some(tool) = chosen {
                ensure!(
                    options.contains(tool),
                    "{name} uses {tool}, which is not one of its options"
                );
            }
            match purpose {
                Purpose::AgentRuntime => ensure!(
                    chosen.is_none()
                        && options
                            .iter()
                            .eq(&RuntimeKind::ALL.map(RuntimeKind::as_str)),
                    "{name} must list every runtime and use none, since the app chooses it"
                ),
                Purpose::ModelServer | Purpose::BrowserTools | Purpose::StepChecker => {
                    ensure!(chosen.is_some(), "{name} must use a tool");
                }
            }
        }
        for kind in RuntimeKind::ALL {
            self.run_by(kind)
                .with_context(|| format!("the tools of {kind}"))?;
        }
        Ok(())
    }

    /// The tool the config chooses for `purpose`; `None` when it is chosen in the app.
    pub fn chosen(&self, purpose: Purpose) -> Option<&str> {
        self.purposes[&purpose].chosen.as_deref()
    }

    /// The tools that can fill `purpose`.
    fn options(&self, purpose: Purpose) -> &[String] {
        &self.purposes[&purpose].options
    }

    /// The name messages use for `tool`.
    pub fn label(&self, tool: &str) -> Result<&str> {
        Ok(&self.tool(tool)?.label)
    }

    /// `tool` on the computer of the host `config` is for, as its official installer brings it.
    /// `values` are those its spec names besides the common ones.
    pub(crate) fn system_tool(
        &self,
        tool: &str,
        config: &HostConfig,
        owner: &HostEnvironment,
        values: Vec<(String, String)>,
    ) -> Result<SystemTool> {
        let Tool { spec, named_by, .. } = self.tool(tool)?;
        let kept = shared(&self.kept, config, owner)?.join(tool);
        let place = Place::for_host(config, owner, (tool, named_by.as_deref()), kept, values)?;
        Ok(SystemTool::new(tool, spec.clone(), place))
    }

    /// The lock of every install and lookup on the computer of the host `config` is for.
    pub(crate) fn install_lock(
        &self,
        config: &HostConfig,
        owner: &HostEnvironment,
    ) -> Result<InstallLock> {
        let file = shared(&self.lock, config, owner)?;
        Ok(InstallLock::new(file, config.settings.install()))
    }

    /// `tool` after everything it needs, each once.
    pub(crate) fn needed_first(&self, tool: &str) -> Result<Vec<&str>> {
        let mut order = Vec::new();
        self.add_needed(tool, &mut Vec::new(), &mut order)?;
        Ok(order)
    }

    /// Every tool after everything it needs.
    fn all_needed_first(&self) -> Result<Vec<&str>> {
        let mut order = Vec::new();
        for tool in self.tools.keys() {
            self.add_needed(tool, &mut Vec::new(), &mut order)?;
        }
        Ok(order)
    }

    fn add_needed<'a>(
        &'a self,
        tool: &str,
        needing: &mut Vec<&'a str>,
        order: &mut Vec<&'a str>,
    ) -> Result<()> {
        let listed = self.tools.get_key_value(tool);
        let (name, tool) = listed.with_context(|| format!("no tool is named {tool}"))?;
        ensure!(
            !needing.contains(&name.as_str()),
            "{name} needs itself, through {}",
            needing.join(", ")
        );
        if order.contains(&name.as_str()) {
            return Ok(());
        }
        needing.push(name);
        for need in &tool.needs {
            self.add_needed(need, needing, order)
                .with_context(|| format!("what {name} needs"))?;
        }
        needing.pop();
        order.push(name);
        Ok(())
    }

    /// The tools the agent `kind` itself runs from: its own, after what that needs.
    pub(crate) fn agent_tools(&self, kind: RuntimeKind) -> Result<Vec<&str>> {
        self.needed_first(self.runtimes.get(&kind).context("none runs as it")?)
    }

    /// Every tool that runs while the runtime `kind` does: its own, the browser server's, and what they
    /// need.
    pub(crate) fn run_by(&self, kind: RuntimeKind) -> Result<Vec<&str>> {
        let mut tools = self.agent_tools(kind)?;
        if let Some(browser) = self.chosen(Purpose::BrowserTools) {
            tools.extend(self.needed_first(browser)?);
        }
        Ok(tools)
    }

    /// The file that scores each step on this computer, and its version.
    pub(crate) fn step_checker(&self) -> Result<(&Build, &str)> {
        let tool = self.chosen(Purpose::StepChecker);
        let spec = &self.tool(tool.context("no tool checks the steps")?)?.spec;
        spec.pinned(Os::current()?)?.context("it is not pinned")
    }

    /// The text of `tool`'s spec file.
    pub fn spec(&self, tool: &str) -> Result<&'static str> {
        Ok(self.tool(tool)?.text)
    }

    fn tool(&self, name: &str) -> Result<&Tool> {
        (self.tools.get(name)).with_context(|| format!("no tool is named {name}"))
    }
}

impl Tool {
    fn new(name: &str, entry: ToolEntry) -> Result<Tool> {
        let text = packaged(name, &entry.spec)?;
        let spec = SystemSpec::load(text).with_context(|| format!("{name}'s spec"))?;
        if let Some(variable) = &entry.named_by {
            ensure!(
                names_a_program(variable),
                "{name} is named by {variable}, which names no program"
            );
        }
        Ok(Tool {
            label: entry.label,
            text,
            spec: Arc::new(spec),
            needs: entry.needs,
            named_by: entry.named_by,
        })
    }
}

/// The `place` that my hosts on the computer of `config` share.
fn shared(place: &PerOs<String>, config: &HostConfig, owner: &HostEnvironment) -> Result<PathBuf> {
    let home = system::home(config.install_home.as_deref(), owner)?;
    Ok(evy_contracts::fill(place.get(Os::current()?), &[("home", &home)]).into())
}

/// The spec file `path`, which `tool` names.
fn packaged(tool: &str, path: &str) -> Result<&'static str> {
    (SPECS.iter())
        .find_map(|(name, text)| (*name == path).then_some(*text))
        .with_context(|| format!("{tool}'s spec {path} is not a packaged file"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use serde_json::{Value, json};

    use super::*;

    /// The packaged file after `edit`, loaded for this machine.
    fn edited(edit: impl FnOnce(&mut Value)) -> Result<Registry> {
        let mut file = serde_json::from_str(DEPENDENCIES_JSON).unwrap();
        edit(&mut file);
        Registry::new(&file.to_string())
    }

    /// Why the packaged file does not load after `edit`.
    fn refused(edit: impl FnOnce(&mut Value)) -> String {
        format!("{:#}", edited(edit).unwrap_err())
    }

    #[test]
    fn every_purpose_names_a_listed_tool() {
        let registry = registry().unwrap();
        for purpose in Purpose::ALL {
            let choice = &registry.purposes[&purpose];
            assert!(!choice.options.is_empty(), "{purpose:?}");
            for tool in choice.options.iter().chain(&choice.chosen) {
                assert!(!registry.label(tool).unwrap().is_empty(), "{tool}");
            }
        }
        for purpose in Purpose::ALL {
            let name = purpose.as_str();
            let missing = refused(|file| {
                file["purposes"].as_object_mut().unwrap().remove(name);
            });
            assert!(missing.contains(name), "{missing}");
        }
    }

    #[test]
    fn a_purpose_without_use_lists_its_options() {
        let registry = registry().unwrap();
        assert_eq!(registry.chosen(Purpose::AgentRuntime), None);
        assert_eq!(
            registry.purposes[&Purpose::AgentRuntime].options,
            RuntimeKind::ALL.map(RuntimeKind::as_str)
        );
        for kind in RuntimeKind::ALL {
            let label = registry.label(kind.as_str()).unwrap();
            assert_eq!(label, kind.display_name());
        }
        let one_runtime = refused(|file| {
            file["purposes"]["agent_runtime"]["options"] = json!(["pi"]);
        });
        assert!(one_runtime.contains("agent_runtime"), "{one_runtime}");
        // What the app chooses cannot be fixed here, and what it does not choose has to be.
        let fixed = refused(|file| file["purposes"]["agent_runtime"]["use"] = json!("pi"));
        assert!(fixed.contains("agent_runtime"), "{fixed}");
        let open = refused(|file| {
            let browser = file["purposes"]["browser_tools"].as_object_mut();
            browser.unwrap().remove("use");
        });
        assert!(open.contains("browser_tools"), "{open}");
    }

    #[test]
    fn an_unknown_tool_fails_at_load() {
        for (at, value) in [
            ("/purposes/browser_tools/use", json!("lynx")),
            ("/purposes/browser_tools/options/0", json!("lynx")),
            ("/purposes/agent_runtime/options/1", json!("lynx")),
            ("/runtimes/pi", json!("lynx")),
        ] {
            let error = refused(|file| *file.pointer_mut(at).unwrap() = value);
            assert!(error.contains("lynx"), "{at}: {error}");
        }
        // Listed, but no option of the purpose that uses it.
        let other = refused(|file| file["purposes"]["browser_tools"]["use"] = json!("pi"));
        assert!(other.contains("browser_tools"), "{other}");
        let asked = registry().unwrap().label("lynx").unwrap_err();
        assert!(asked.to_string().contains("lynx"), "{asked}");
    }

    #[test]
    fn every_spec_is_a_packaged_file() {
        let file: Dependencies = serde_json::from_str(DEPENDENCIES_JSON).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (tool, entry) in &file.tools {
            let text = std::fs::read_to_string(root.join(&entry.spec)).unwrap();
            assert_eq!(registry().unwrap().spec(tool).unwrap(), text, "{tool}");
        }
        let spec = "config/install/lynx.json";
        let missing = refused(|file| file["tools"]["pi"]["spec"] = json!(spec));
        assert!(missing.contains(spec), "{missing}");
    }

    /// Both platforms' steps, besides what the types ask for.
    #[test]
    fn every_install_spec_loads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/install");
        let mut loaded = 0;
        for entry in std::fs::read_dir(root).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let Some(tool) = name.strip_suffix(".json") else {
                continue;
            };
            if ["elevate", "homebrew", "messages"].contains(&tool) {
                continue;
            }
            let text = packaged(tool, &format!("config/install/{name}")).unwrap();
            SystemSpec::load(text).unwrap();
            assert!(registry().unwrap().label(tool).is_ok(), "{tool}");
            loaded += 1;
        }
        assert_eq!(loaded, 7);
    }

    #[test]
    fn a_source_that_is_not_https_is_refused_at_load() {
        for (tool, sources) in [
            ("ollama", 4),
            ("node", 3),
            ("pi", 2),
            ("pi-acp", 1),
            ("hermes", 3),
            ("chrome-devtools-mcp", 1),
            ("catboost", 3),
        ] {
            let text = packaged(tool, &format!("config/install/{tool}.json")).unwrap();
            let named: BTreeSet<&str> = (text.split('"'))
                .filter(|word| word.starts_with("https:"))
                .collect();
            assert_eq!(named.len(), sources, "{named:?}");
            for source in named {
                let plain = source.replacen("https", "http", 1);
                let edited = text.replace(source, &plain);
                let error = SystemSpec::load(&edited).unwrap_err().to_string();
                assert!(error.contains(&plain), "{error}");
            }
        }
    }

    #[test]
    fn a_tool_without_an_index_cannot_be_looked_up_in_it() {
        let text = packaged("pi", "config/install/pi.json").unwrap();
        let mut spec: Value = serde_json::from_str(text).unwrap();
        spec["newest"] = json!("index");
        let error = SystemSpec::load(&spec.to_string()).unwrap_err().to_string();
        assert!(error.contains("no step with a release index"), "{error}");
    }

    #[test]
    fn what_an_official_install_needs_is_checked_at_load() {
        for (at, value, says) in [
            ("/tools/pi/needs/0", "lynx", "lynx"),
            ("/tools/pi/needs/0", "pi-acp", "needs itself"),
            ("/tools/hermes/named_by", "EVY_MODEL", "EVY_MODEL"),
            ("/tools/pi-acp/named_by", "EVY_LYNX", "EVY_LYNX"),
        ] {
            let error = refused(|file| *file.pointer_mut(at).unwrap() = json!(value));
            assert!(error.contains(says), "{at}: {error}");
        }
    }
}
