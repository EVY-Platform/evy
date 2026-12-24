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

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

use recipe::{Plan, TOOLCHAIN, platform};
use system::SystemSpec;

const DEPENDENCIES_JSON: &str = include_str!("../../../../config/dependencies.json");

/// The spec files a tool may name.
const SPECS: [(&str, &str); 4] = [
    (
        "config/install/ollama.json",
        include_str!("../../../../config/install/ollama.json"),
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
    Recipe(Box<Plan>),
    System(Arc<SystemSpec>),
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
        let Dependencies { purposes, tools } = serde_json::from_str(text)?;
        let tools = (tools.into_iter())
            .map(|(name, entry)| Ok((name.clone(), Tool::new(&name, entry, platform)?)))
            .collect::<Result<_>>()?;
        let registry = Registry { purposes, tools };
        registry.validate()?;
        Ok(registry)
    }

    fn validate(&self) -> Result<()> {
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
            Install::Recipe(plan) => Ok(plan),
            Install::System(_) => bail!("{tool} has no install recipe"),
        }
    }

    /// How the `system` provider finds and installs `tool`.
    pub(crate) fn system(&self, tool: &str) -> Result<Arc<SystemSpec>> {
        match &self.tool(tool)?.install {
            Install::System(spec) => Ok(spec.clone()),
            Install::Recipe(_) => bail!("{tool} has no official installer"),
        }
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
        let (_, spec) = (SPECS.iter())
            .find(|(path, _)| *path == entry.spec)
            .with_context(|| format!("{name}'s spec {} is not a packaged file", entry.spec))?;
        let folder = entry.folder.as_deref().unwrap_or(name);
        let install = match entry.provider {
            ProviderKind::Recipe => {
                let plan = Plan::new(folder, &entry.label, spec, &TOOLCHAIN, platform)?;
                Install::Recipe(Box::new(plan))
            }
            ProviderKind::System => {
                let spec = SystemSpec::parse(spec).with_context(|| format!("{name}'s spec"))?;
                Install::System(Arc::new(spec))
            }
        };
        Ok(Tool {
            label: entry.label,
            spec,
            install,
        })
    }
}

#[cfg(test)]
mod tests {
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
