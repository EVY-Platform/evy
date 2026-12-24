//! The tools EVY installs and what each is for. `config/dependencies.json` names the tool of each
//! purpose, and for each tool how it is installed; [`Registry`] is that file, checked. What a tool
//! consists of is in its spec, which its provider reads.

mod command;
mod download;
pub(crate) mod elevate;
pub(crate) mod installs;
pub mod progress;
pub mod provider;
pub mod recipe;
pub(crate) mod system;
pub mod toolset;

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use evy_contracts::os::{Os, PerOs};
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

use crate::config::HostConfig;
use crate::config::environment::names_a_program;
use recipe::{HostEnvironment, Plan, TOOLCHAIN, platform};
use system::{Place, SystemSpec, SystemTool};

const DEPENDENCIES_JSON: &str = include_str!("../../../../config/dependencies.json");

/// The spec files a tool may name.
const SPECS: [(&str, &str); 9] = [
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
        "config/runtimes/pi/install.json",
        include_str!("../../../../config/runtimes/pi/install.json"),
    ),
    (
        "config/runtimes/hermes/install.json",
        include_str!("../../../../config/runtimes/hermes/install.json"),
    ),
    (
        "config/runtimes/browser/install.json",
        include_str!("../../../../config/runtimes/browser/install.json"),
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
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependencies {
    /// The file a host locks while it runs an official installer. `{home}` is the owner's home.
    lock: PerOs<String>,
    purposes: BTreeMap<Purpose, Choice>,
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
    /// The install folder's prefix, when it is not the tool's own name.
    folder: Option<String>,
    provider: ProviderKind,
    /// One of [`SPECS`].
    spec: String,
    /// The tools it runs with: they are there before it is looked for. For the `system` provider.
    #[serde(default)]
    needs: Vec<String>,
    /// The variable with which I name its program. For the `system` provider.
    named_by: Option<String>,
    /// For a tool of the `recipe` provider: how the `system` provider installs it.
    official: Option<OfficialEntry>,
}

/// The `system` provider's side of a tool whose `provider` is still `recipe`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialEntry {
    spec: String,
    #[serde(default)]
    needs: Vec<String>,
    named_by: Option<String>,
}

/// Who installs a tool, and so what its spec holds.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProviderKind {
    /// The pinned installer in EVY's data folder ([`recipe`]).
    Recipe,
    /// The tool's official installer, in its official place ([`system`]).
    System,
}

/// What a tool's spec says, read by its provider.
#[derive(Debug)]
enum Install {
    Recipe {
        plan: Box<Plan>,
        official: Option<Official>,
    },
    System(Official),
}

/// How the `system` provider finds and installs a tool.
#[derive(Debug)]
struct Official {
    spec: Arc<SystemSpec>,
    needs: Vec<String>,
    named_by: Option<String>,
}

#[derive(Debug)]
struct Tool {
    label: String,
    spec: &'static str,
    install: Install,
}

/// `config/dependencies.json` for this machine.
#[derive(Debug)]
pub struct Registry {
    lock: PerOs<String>,
    purposes: BTreeMap<Purpose, Choice>,
    tools: BTreeMap<String, Tool>,
}

static REGISTRY: LazyLock<std::result::Result<Registry, String>> = LazyLock::new(|| {
    platform()
        .and_then(|platform| Registry::new(DEPENDENCIES_JSON, &platform))
        .map_err(|e| format!("config/dependencies.json: {e:#}"))
});

/// The packaged registry. The engine reads it before it starts anything, so a tool that is not
/// listed or cannot be installed on this machine stops the start.
pub fn registry() -> Result<&'static Registry> {
    REGISTRY.as_ref().map_err(|e| anyhow!("{e}"))
}

impl Registry {
    fn new(text: &str, platform: &str) -> Result<Registry> {
        let Dependencies {
            lock,
            purposes,
            tools,
        } = serde_json::from_str(text)?;
        let tools = (tools.into_iter())
            .map(|(name, entry)| Ok((name.clone(), Tool::new(&name, entry, platform)?)))
            .collect::<Result<_>>()?;
        let registry = Registry {
            lock,
            purposes,
            tools,
        };
        registry.validate()?;
        Ok(registry)
    }

    fn validate(&self) -> Result<()> {
        for (name, tool) in &self.tools {
            if tool.official().is_some() {
                self.needed_first(name)?;
            }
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
                Purpose::BrowserTools => {
                    let tool = chosen.as_ref();
                    self.plan(tool.with_context(|| format!("{name} must use a tool"))?)?;
                }
                Purpose::ModelServer => {
                    let tool = chosen.as_ref();
                    self.system(tool.with_context(|| format!("{name} must use a tool"))?)?;
                }
            }
        }
        Ok(())
    }

    /// The tool the config chooses for `purpose`; `None` when it is chosen in the app.
    pub fn chosen(&self, purpose: Purpose) -> Option<&str> {
        self.purposes[&purpose].chosen.as_deref()
    }

    /// The name messages use for `tool`.
    pub fn label(&self, tool: &str) -> Result<&str> {
        Ok(&self.tool(tool)?.label)
    }

    /// What the `recipe` provider installs for `tool` on this machine.
    pub fn plan(&self, tool: &str) -> Result<&Plan> {
        match &self.tool(tool)?.install {
            Install::Recipe { plan, .. } => Ok(plan),
            Install::System(_) => bail!("{tool} has no install recipe"),
        }
    }

    /// How the `system` provider finds and installs `tool`.
    pub(crate) fn system(&self, tool: &str) -> Result<Arc<SystemSpec>> {
        match &self.tool(tool)?.install {
            Install::System(official) => Ok(official.spec.clone()),
            Install::Recipe { .. } => bail!("{tool} has no official installer"),
        }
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
        let Official { spec, named_by, .. } = self.official(tool)?;
        let place = Place::for_host(config, owner, tool, named_by.as_deref(), values)?;
        Ok(SystemTool::new(tool, spec.clone(), place))
    }

    fn official(&self, tool: &str) -> Result<&Official> {
        let official = self.tool(tool)?.official();
        official.with_context(|| format!("{tool} has no official installer"))
    }

    fn lock(&self) -> Result<&str> {
        Ok(self.lock.get(Os::current()?))
    }

    /// `tool` after everything it needs, each once.
    fn needed_first(&self, tool: &str) -> Result<Vec<&str>> {
        let mut order = Vec::new();
        self.add_needed(tool, &mut Vec::new(), &mut order)?;
        Ok(order)
    }

    fn add_needed<'a>(
        &'a self,
        tool: &str,
        needing: &mut Vec<&'a str>,
        order: &mut Vec<&'a str>,
    ) -> Result<()> {
        let listed = self.tools.get_key_value(tool);
        let (name, _) = listed.with_context(|| format!("no tool is named {tool}"))?;
        ensure!(
            !needing.contains(&name.as_str()),
            "{name} needs itself, through {}",
            needing.join(", ")
        );
        if order.contains(&name.as_str()) {
            return Ok(());
        }
        needing.push(name);
        for need in &self.official(name)?.needs {
            self.add_needed(need, needing, order)
                .with_context(|| format!("what {name} needs"))?;
        }
        needing.pop();
        order.push(name);
        Ok(())
    }

    /// The text of `tool`'s spec file.
    pub fn spec(&self, tool: &str) -> Result<&'static str> {
        Ok(self.tool(tool)?.spec)
    }

    fn tool(&self, name: &str) -> Result<&Tool> {
        (self.tools.get(name)).with_context(|| format!("no tool is named {name}"))
    }
}

impl Tool {
    fn new(name: &str, entry: ToolEntry, platform: &str) -> Result<Tool> {
        let spec = packaged(name, &entry.spec)?;
        let folder = entry.folder.as_deref().unwrap_or(name);
        let install = match entry.provider {
            ProviderKind::Recipe => {
                ensure!(
                    entry.needs.is_empty() && entry.named_by.is_none(),
                    "{name} is installed by its recipe, which has no needs and no variable"
                );
                let plan = Plan::new(folder, &entry.label, spec, &TOOLCHAIN, platform)?;
                let official = (entry.official)
                    .map(|entry| Official::new(name, entry))
                    .transpose()?;
                Install::Recipe {
                    plan: Box::new(plan),
                    official,
                }
            }
            ProviderKind::System => {
                ensure!(
                    entry.official.is_none(),
                    "{name} has its official installer already"
                );
                let entry = OfficialEntry {
                    spec: entry.spec,
                    needs: entry.needs,
                    named_by: entry.named_by,
                };
                Install::System(Official::new(name, entry)?)
            }
        };
        Ok(Tool {
            label: entry.label,
            spec,
            install,
        })
    }

    fn official(&self) -> Option<&Official> {
        match &self.install {
            Install::System(official) => Some(official),
            Install::Recipe { official, .. } => official.as_ref(),
        }
    }
}

impl Official {
    fn new(name: &str, entry: OfficialEntry) -> Result<Official> {
        let spec = SystemSpec::load(packaged(name, &entry.spec)?);
        if let Some(variable) = &entry.named_by {
            ensure!(
                names_a_program(variable),
                "{name} is named by {variable}, which names no program"
            );
        }
        Ok(Official {
            spec: Arc::new(spec.with_context(|| format!("{name}'s spec"))?),
            needs: entry.needs,
            named_by: entry.named_by,
        })
    }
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
        Registry::new(&file.to_string(), &platform().unwrap())
    }

    /// Why the packaged file does not load after `edit`.
    fn refused(edit: impl FnOnce(&mut Value)) -> String {
        format!("{:#}", edited(edit).unwrap_err())
    }

    /// The prefix of the folder `tool` is installed in: what stands before its identity.
    fn folder(registry: &Registry, tool: &str) -> String {
        let dir = registry.plan(tool).unwrap().dir(Path::new(""));
        let (prefix, _) = dir.to_str().unwrap().rsplit_once('-').unwrap();
        prefix.to_owned()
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
        ] {
            let error = refused(|file| *file.pointer_mut(at).unwrap() = value);
            assert!(error.contains("lynx"), "{at}: {error}");
        }
        // Listed, but no option of the purpose that uses it.
        let other = refused(|file| file["purposes"]["browser_tools"]["use"] = json!("pi"));
        assert!(other.contains("browser_tools"), "{other}");
        let asked = registry().unwrap().plan("lynx").unwrap_err();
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
        let spec = "config/runtimes/lynx/install.json";
        let missing = refused(|file| file["tools"]["pi"]["spec"] = json!(spec));
        assert!(missing.contains(spec), "{missing}");
        // Listed, but EVY has no downloads for this machine.
        let error = Registry::new(DEPENDENCIES_JSON, "plan9-mips").unwrap_err();
        assert!(error.to_string().contains("plan9-mips"), "{error}");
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
            if ["elevate", "messages"].contains(&tool) {
                continue;
            }
            let text = packaged(tool, &format!("config/install/{name}")).unwrap();
            SystemSpec::load(text).unwrap();
            assert!(registry().unwrap().official(tool).is_ok(), "{tool}");
            loaded += 1;
        }
        assert_eq!(loaded, 6);
    }

    #[test]
    fn a_source_that_is_not_https_is_refused_at_load() {
        for (tool, sources) in [("ollama", 2), ("node", 3), ("pi", 1), ("hermes", 1)] {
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
    fn what_an_official_install_needs_is_checked_at_load() {
        for (at, value, says) in [
            ("/tools/pi/official/needs/0", "lynx", "lynx"),
            ("/tools/pi/official/needs/0", "pi-acp", "needs itself"),
            ("/tools/pi/official/named_by", "EVY_MODEL", "EVY_MODEL"),
            ("/tools/pi-acp/named_by", "EVY_LYNX", "EVY_LYNX"),
        ] {
            let error = refused(|file| *file.pointer_mut(at).unwrap() = json!(value));
            assert!(error.contains(says), "{at}: {error}");
        }
        for (tool, field, value) in [
            ("pi", "needs", json!(["node"])),
            ("pi", "named_by", json!("EVY_PI")),
            (
                "node",
                "official",
                json!({ "spec": "config/install/node.json" }),
            ),
        ] {
            let error = refused(|file| file["tools"][tool][field] = value);
            assert!(error.starts_with(tool), "{tool} {field}: {error}");
        }
    }

    #[test]
    fn each_purpose_takes_a_tool_of_its_provider() {
        let registry = registry().unwrap();
        let server = registry.chosen(Purpose::ModelServer).unwrap();
        registry.system(server).unwrap();
        assert!(registry.plan(server).is_err());
        assert!(registry.system("pi").is_err());
        for (purpose, tool) in [("model_server", "pi"), ("browser_tools", "ollama")] {
            let other = refused(|file| {
                file["purposes"][purpose] = json!({ "use": tool, "options": [tool] });
            });
            assert!(other.contains(tool), "{other}");
        }
    }

    #[test]
    fn a_tools_folder_defaults_to_its_name() {
        for kind in RuntimeKind::ALL {
            assert_eq!(folder(registry().unwrap(), kind.as_str()), kind.as_str());
        }
        let moved = edited(|file| file["tools"]["pi"]["folder"] = json!("agent")).unwrap();
        assert_eq!(folder(&moved, "pi"), "agent");
    }

    #[test]
    fn browser_support_keeps_its_install_folder() {
        let registry = registry().unwrap();
        let tool = registry.chosen(Purpose::BrowserTools).unwrap();
        assert_eq!(folder(registry, tool), "browser");
        assert_eq!(registry.label(tool).unwrap(), "browser support");
    }
}
