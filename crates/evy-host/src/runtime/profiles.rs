//! The managed runtime profiles, rendered from the native templates under `config/runtimes/`
//! plus the shared settings (model id, reasoning effort, runtime base URL, context) and this
//! launch's tool endpoint. Templates never hold a value the settings own; rendering is
//! structured (JSON and YAML trees, never text substitution), so any model name round-trips.
//!
//! Every profile loads EVY's hook ([`native_tools`]): Pi's settings name the extension and keep
//! Pi from discovering any other in its agent folder, Hermes' config enables the plugin with a
//! hook timeout that outlasts EVY's wait for a decision. The enabled tool groups turn on the
//! runtime's own tools (Pi's `defaultTools`, Hermes' ACP toolsets), and the browser's MCP server
//! is always named beside EVY's. Hermes' saved command exceptions are emptied on every
//! render.
//!
//! Lifecycle and file permissions stay with the adapters.

use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use data_encoding::HEXLOWER;
use serde_json::{Map, Value, json};

use crate::config::{ModelSettings, ToolSettings};
use crate::contracts::SESSIONS;
use crate::runtime::RuntimeKind;
use crate::runtime::browser::LaunchGroups;
use crate::runtime::native_tools;
use crate::tools::ToolEndpoint;

pub(crate) const PI_MODELS_JSON: &str = include_str!("../../../../config/runtimes/pi/models.json");
pub(crate) const PI_SETTINGS_JSON: &str =
    include_str!("../../../../config/runtimes/pi/settings.json");
pub(crate) const PI_MCP_JSON: &str = include_str!("../../../../config/runtimes/pi/mcp.json");
pub const PI_SYSTEM_MD: &str = include_str!("../../../../config/runtimes/pi/SYSTEM.md");
pub(crate) const HERMES_CONFIG_YAML: &str =
    include_str!("../../../../config/runtimes/hermes/config.yaml");

/// A template parsed and checked once; a malformed template is a build defect (tested).
struct Templates {
    pi_models: Value,
    pi_settings: Value,
    pi_mcp: PiMcp,
    pi_provider: String,
    pi_budget: PiBudget,
    hermes: Value,
    hermes_provider: String,
}

/// The fixed fields of Pi's `mcp.json`, in Pi's own words.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PiMcp {
    /// EVY's server.
    evy: Map<String, Value>,
    /// The browser's server.
    browser: Map<String, Value>,
    /// The exposure of each tool of the browser group (`toolExposure`).
    browser_tool: String,
}

static TEMPLATES: LazyLock<Templates> =
    LazyLock::new(|| Templates::load().unwrap_or_else(|e| panic!("{e:#}")));

impl Templates {
    fn load() -> Result<Templates> {
        let pi_models: Value = serde_json::from_str(PI_MODELS_JSON)
            .context("parsing config/runtimes/pi/models.json")?;
        let pi_settings: Value = serde_json::from_str(PI_SETTINGS_JSON)
            .context("parsing config/runtimes/pi/settings.json")?;
        let pi_mcp: PiMcp =
            serde_json::from_str(PI_MCP_JSON).context("parsing config/runtimes/pi/mcp.json")?;
        let hermes: Value = serde_saphyr::from_str(HERMES_CONFIG_YAML)
            .context("parsing config/runtimes/hermes/config.yaml")?;

        let Some(providers) = pi_models["providers"].as_object() else {
            bail!("pi/models.json: providers must be an object");
        };
        let [(pi_provider, provider)] = providers.iter().collect::<Vec<_>>()[..] else {
            bail!("pi/models.json must declare exactly one provider");
        };
        reject_owned(provider, &["baseUrl"], "pi/models.json provider")?;
        let Some([model]) = provider["models"].as_array().map(Vec::as_slice) else {
            bail!("pi/models.json must declare exactly one model");
        };
        reject_owned(
            model,
            &["id", "name", "contextWindow", "samplingParams"],
            "pi/models.json model",
        )?;
        if !provider["api"].is_string() {
            bail!("pi/models.json: the provider needs an api");
        }
        reject_owned(
            &pi_settings,
            &["defaultProvider", "defaultModel"],
            "pi/settings.json",
        )?;
        let number = |v: &Value, what: &str| {
            v.as_u64()
                .with_context(|| format!("{what} must be a token count"))
        };
        let pi_budget = PiBudget {
            max_output: number(&model["maxTokens"], "pi/models.json maxTokens")?,
            reserve: number(
                &pi_settings["compaction"]["reserveTokens"],
                "pi/settings.json compaction.reserveTokens",
            )?,
            keep_recent: number(
                &pi_settings["compaction"]["keepRecentTokens"],
                "pi/settings.json compaction.keepRecentTokens",
            )?,
        };

        let Some(hermes_model) = hermes["model"].as_object() else {
            bail!("hermes/config.yaml: model must be a mapping");
        };
        let Some(hermes_provider) = hermes_model.get("provider").and_then(Value::as_str) else {
            bail!("hermes/config.yaml: model.provider is required");
        };
        if !hermes["agent"].is_object() {
            bail!("hermes/config.yaml: agent must be a mapping");
        }
        reject_owned(
            &hermes["agent"],
            &["reasoning_effort"],
            "hermes/config.yaml agent",
        )?;
        reject_owned(
            &hermes["model"],
            &["default", "base_url", "context_length", "ollama_num_ctx"],
            "hermes/config.yaml model",
        )?;
        if !hermes["platform_toolsets"]["acp"].is_array() {
            bail!("hermes/config.yaml: platform_toolsets.acp must be a list");
        }
        for owned in ["mcp_servers", "plugins"] {
            if hermes.get(owned).is_some() {
                bail!("hermes/config.yaml: {owned} is written by EVY");
            }
        }
        if hermes["approvals"]["mode"] != json!(native_tools::hermes().approvals_mode) {
            bail!(
                "hermes/config.yaml: approvals.mode must be {}",
                native_tools::hermes().approvals_mode
            );
        }
        if hermes["terminal"]["home_mode"] != json!(native_tools::hermes().home_mode) {
            bail!(
                "hermes/config.yaml: terminal.home_mode must be {}",
                native_tools::hermes().home_mode
            );
        }
        if hermes["approvals"]["timeout"].as_u64().is_none() {
            bail!("hermes/config.yaml: approvals.timeout must be a number of seconds");
        }
        if hermes[&native_tools::hermes().allowlist_key] != json!([]) {
            bail!(
                "hermes/config.yaml: {} must be empty",
                native_tools::hermes().allowlist_key
            );
        }
        if !pi_settings["extensions"].is_array() {
            bail!("pi/settings.json: extensions must be a list");
        }
        reject_owned(
            &pi_settings,
            &["defaultTools", native_tools::pi_command_setting()],
            "pi/settings.json",
        )?;
        Ok(Templates {
            pi_provider: pi_provider.clone(),
            hermes_provider: hermes_provider.to_owned(),
            pi_models,
            pi_settings,
            pi_mcp,
            pi_budget,
            hermes,
        })
    }
}

fn reject_owned(value: &Value, owned: &[&str], what: &str) -> Result<()> {
    for key in owned {
        if value.get(key).is_some() {
            bail!("{what} must not set {key}: EVY's settings own it");
        }
    }
    Ok(())
}

/// Pi's own token budgets (from its templates), checked against the shared context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PiBudget {
    pub max_output: u64,
    pub reserve: u64,
    pub keep_recent: u64,
}

pub fn pi_budget() -> PiBudget {
    TEMPLATES.pi_budget
}

/// Pi's provider: the key in `models.json` and its `api`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiProvider {
    pub name: String,
    pub api: String,
}

pub fn pi_provider() -> PiProvider {
    let t = &*TEMPLATES;
    PiProvider {
        name: t.pi_provider.clone(),
        api: t.pi_models["providers"][&t.pi_provider]["api"]
            .as_str()
            .expect("checked at load")
            .to_owned(),
    }
}

/// What a runtime's cached sessions were produced by. Ports and tokens are not part of it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RuntimeIdentity {
    pub model: String,
    pub provider: String,
}

impl RuntimeIdentity {
    /// What the store records: a digest of the identity, never the identity itself.
    pub fn digest(&self, kind: RuntimeKind) -> String {
        use sha2::{Digest as _, Sha256};
        let identity = json!({
            "runtime": kind,
            "model": self.model,
            "provider": self.provider,
        });
        HEXLOWER.encode(&Sha256::digest(identity.to_string().as_bytes()))
    }
}

pub fn identity_key(kind: RuntimeKind) -> String {
    format!("{}{}", SESSIONS.identity_setting_prefix, kind.as_str())
}

pub fn identity(kind: RuntimeKind, model: &ModelSettings) -> RuntimeIdentity {
    let provider = match kind {
        RuntimeKind::Pi => TEMPLATES.pi_provider.clone(),
        RuntimeKind::Hermes => TEMPLATES.hermes_provider.clone(),
    };
    RuntimeIdentity {
        model: model.id().to_owned(),
        provider,
    }
}

/// The four files of Pi's `agent/` directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiProfile {
    pub models_json: String,
    pub settings_json: String,
    /// Holds this launch's credential: written owner-only.
    pub mcp_json: String,
    pub system_md: &'static str,
}

/// How long a check can take before its answer: reading its body and the wait for a decision,
/// which EVY's look at its file is part of.
fn before_answer(tools: &ToolSettings) -> std::time::Duration {
    tools.body_wait.saturating_add(tools.check_wait)
}

/// Hermes' `plugins.hook_callback_timeout`, in whole seconds: everything before a check's
/// answer plus the reply margin, rounded up. Hermes blocks a call whose hook outlives it.
pub(crate) fn hermes_hook_timeout(tools: &ToolSettings) -> u64 {
    before_answer(tools)
        .saturating_add(tools.reply_margin)
        .as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(u64::MAX)
}

/// Hermes gives up on what it waits for at its own timeouts: the hook's answer must outlast
/// everything before it, its own approval question EVY's wait for a decision, and Hermes
/// refuses a hook timeout above its maximum.
pub(crate) fn check_hermes_timeouts(tools: &ToolSettings) -> Result<()> {
    let approvals = TEMPLATES.hermes["approvals"]["timeout"]
        .as_u64()
        .expect("checked at load");
    let hook = hermes_hook_timeout(tools);
    if hook > native_tools::hermes_max_hook_timeout_s() {
        bail!(
            "plugins.hook_callback_timeout ({hook} s: tools.body_wait_ms, EVY's wait for a \
             decision and the reply margin) is above Hermes' maximum of {} s",
            native_tools::hermes_max_hook_timeout_s()
        );
    }
    for (what, seconds, wait) in [
        ("plugins.hook_callback_timeout", hook, before_answer(tools)),
        ("approvals.timeout", approvals, tools.check_wait),
    ] {
        if std::time::Duration::from_secs(seconds) <= wait {
            bail!(
                "hermes/config.yaml: {what} ({seconds} s) must be longer than EVY's wait before \
                 it answers ({} ms)",
                wait.as_millis()
            );
        }
    }
    Ok(())
}

/// Pi's profile, loading the hook at `hook` and running every command after `command_prefix`
/// (`None` until a launch has one: no Pi runs on that profile).
pub(crate) fn render_pi(
    model: &ModelSettings,
    tools: Option<&ToolEndpoint>,
    launch: &LaunchGroups,
    hook: &std::path::Path,
    command_prefix: Option<&str>,
) -> Result<PiProfile> {
    let t = &*TEMPLATES;
    let mut models = t.pi_models.clone();
    let provider = &mut models["providers"][&t.pi_provider];
    provider["baseUrl"] = json!(model.runtime_base().as_str());
    let entry = &mut provider["models"][0];
    entry["id"] = json!(model.id());
    entry["name"] = json!(model.label());
    entry["contextWindow"] = json!(model.pi_context());
    entry["samplingParams"] = json!({"reasoning_effort": model.reasoning_effort()});

    let mut settings = t.pi_settings.clone();
    settings["defaultProvider"] = json!(t.pi_provider);
    settings["defaultModel"] = json!(model.id());
    settings["defaultTools"] = json!(native_tools::builtin_tools(RuntimeKind::Pi, &launch.groups));
    settings["extensions"]
        .as_array_mut()
        .expect("checked at load")
        .push(json!(hook.to_string_lossy()));
    if let Some(prefix) = command_prefix {
        settings[native_tools::pi_command_setting()] = json!(prefix);
    }

    let mut servers: Map<String, Value> = tools
        .map(|tools| {
            let mut server = Value::Object(t.pi_mcp.evy.clone());
            server["url"] = json!(tools.url());
            server["headers"] = json!({"Authorization": tools.authorization()});
            (tools.server_name().to_owned(), server)
        })
        .into_iter()
        .collect();
    let browser = &launch.browser;
    let mut server = Value::Object(t.pi_mcp.browser.clone());
    server["command"] = json!(browser.command);
    server["args"] = json!(browser.args);
    server["env"] = json!(browser.env);
    server["toolExposure"] = (browser.tools.iter())
        .map(|tool| (tool.clone(), json!(t.pi_mcp.browser_tool)))
        .collect();
    servers.insert(browser.name.clone(), server);

    Ok(PiProfile {
        models_json: serde_json::to_string_pretty(&models)?,
        settings_json: serde_json::to_string_pretty(&settings)?,
        mcp_json: serde_json::to_string_pretty(&json!({"mcpServers": servers}))?,
        system_md: PI_SYSTEM_MD,
    })
}

/// Hermes' `profiles/<profile>/config.yaml`.
pub(crate) fn render_hermes(
    model: &ModelSettings,
    tools: Option<&ToolEndpoint>,
    launch: &LaunchGroups,
    timing: &ToolSettings,
) -> Result<String> {
    let mut config = TEMPLATES.hermes.clone();
    // A saved "always allow" never survives a start (the template's list is empty).
    config[&native_tools::hermes().allowlist_key] = json!([]);
    // EVY's plugin alone: Hermes skips a plugin that fails to import, and the attach is what
    // proves this one loaded.
    config["plugins"] = json!({
        "enabled": [native_tools::hermes_plugin()],
        "hook_callback_timeout": hermes_hook_timeout(timing),
    });
    config["platform_toolsets"]["acp"]
        .as_array_mut()
        .expect("checked at load")
        .extend(
            native_tools::hermes_toolsets(&launch.groups)
                .into_iter()
                .map(Value::from),
        );
    let m = &mut config["model"];
    m["default"] = json!(model.id());
    m["base_url"] = json!(model.runtime_base().as_str());
    m["context_length"] = json!(model.ollama_context());
    m["ollama_num_ctx"] = json!(model.ollama_context());
    config["agent"]["reasoning_effort"] = json!(model.reasoning_effort());
    if let Some(tools) = tools {
        let name = tools.server_name();
        // The ACP toolset must name the server, or Hermes hides its tools from the model.
        config["platform_toolsets"]["acp"]
            .as_array_mut()
            .expect("checked at load")
            .push(json!(name));
        // The gateway multiplexes the profile, which cannot inherit a token from its launch
        // environment: the file is written owner-only.
        config["mcp_servers"] = json!({name: {
            "url": tools.url(),
            "headers": {"Authorization": tools.authorization()},
        }});
    }
    // The browser's own MCP server: Hermes starts it, and the hook asks before each of its tools.
    let server = &launch.browser;
    config["platform_toolsets"]["acp"]
        .as_array_mut()
        .expect("checked at load")
        .push(json!(server.name));
    config["mcp_servers"][&server.name] = json!({
        "command": server.command,
        "args": server.args,
        "env": server.env,
        "tools": {"include": server.tools},
    });
    serde_saphyr::to_string(&config).context("writing the Hermes profile")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Environment, Os, Settings};
    use crate::runtime::native_tools::ToolGroup;

    /// Overrides and what both profiles must then say.
    #[derive(serde::Deserialize)]
    struct Overridden {
        env: std::collections::BTreeMap<String, String>,
        model: String,
        base_url: String,
        pi_context: u64,
        hermes_context: u64,
    }

    #[derive(serde::Deserialize)]
    struct ToolCase {
        pi: Value,
        hermes_acp: Value,
        hermes_mcp_servers: Value,
    }

    /// Both profiles with the files and the browser group on.
    #[derive(serde::Deserialize)]
    struct NativeCase {
        pi_default_tools: Value,
        hermes_acp: Value,
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        /// Where the Pi profiles load EVY's hook from.
        hook: std::path::PathBuf,
        native_tools: NativeCase,
        /// The tools the model sees, by the browser server's names, in catalog order.
        browser_tools: Vec<String>,
        overridden: Overridden,
        punctuated_models: Vec<String>,
        tool_server: ToolCase,
        other_model: String,
        reasoning_effort: String,
        /// Context overrides that change rendered profiles but never a runtime's identity.
        presentation_only: Vec<std::collections::BTreeMap<String, String>>,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/profiles.json"
        ))
        .unwrap()
    }

    /// Resolved for one OS, so the packaged model is the same on every test platform.
    fn settings(env: &std::collections::BTreeMap<String, String>) -> Settings {
        Settings::resolve_for(Os::Macos, &Environment::from_pairs(env)).unwrap()
    }

    /// The packaged settings with only the model changed.
    fn other_model() -> Settings {
        let name = crate::config::environment::name(crate::config::defaults::EnvTarget::Model);
        settings(&std::collections::BTreeMap::from([(
            name.to_owned(),
            fixture().other_model,
        )]))
    }

    fn parse_yaml(text: &str) -> Value {
        serde_saphyr::from_str(text).unwrap()
    }

    /// A launch with `groups` on, whose browser server is not installed.
    fn launch(groups: &[ToolGroup]) -> LaunchGroups {
        LaunchGroups {
            groups: groups.to_vec(),
            browser: crate::runtime::browser::fixture_server(std::path::Path::new("installs")),
        }
    }

    /// The profiles with the browser alone on.
    fn plain_pi(model: &ModelSettings, tools: Option<&ToolEndpoint>) -> Result<PiProfile> {
        render_pi(
            model,
            tools,
            &launch(&[ToolGroup::Browser]),
            &fixture().hook,
            None,
        )
    }

    fn plain_hermes(model: &ModelSettings, tools: Option<&ToolEndpoint>) -> Result<String> {
        render_hermes(
            model,
            tools,
            &launch(&[ToolGroup::Browser]),
            &Settings::defaults().tools(),
        )
    }

    #[test]
    fn templates_load_and_own_no_shared_fields() {
        Templates::load().unwrap();
        assert!(pi_budget().max_output > 0);
        assert!(!pi_provider().api.is_empty());
    }

    #[test]
    fn both_profiles_name_the_settings_model_provider_and_the_browser_alone() {
        let settings = Settings::defaults();
        let model = settings.model();
        let pi = plain_pi(model, None).unwrap();
        let models: Value = serde_json::from_str(&pi.models_json).unwrap();
        let provider = &models["providers"][&pi_provider().name];
        assert_eq!(provider["baseUrl"], json!(model.runtime_base().as_str()));
        assert_eq!(provider["api"], json!(pi_provider().api));
        let entry = &provider["models"][0];
        assert_eq!(entry["id"], json!(model.id()));
        assert_eq!(entry["name"], json!(model.label()));
        assert_eq!(entry["contextWindow"], json!(model.pi_context()));
        let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
        assert_eq!(pi_settings["defaultProvider"], json!(pi_provider().name));
        assert_eq!(pi_settings["defaultModel"], json!(model.id()));
        assert_eq!(pi_settings["defaultTools"], json!([]));
        let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        let browser = launch(&[]).browser.name;
        let servers = mcp["mcpServers"].as_object().unwrap();
        assert_eq!(servers.keys().collect::<Vec<_>>(), [&browser]);

        let hermes = parse_yaml(&plain_hermes(model, None).unwrap());
        let entry = &hermes["model"];
        assert_eq!(entry["provider"], json!(TEMPLATES.hermes_provider));
        assert_eq!(entry["default"], json!(model.id()));
        assert_eq!(entry["base_url"], json!(model.runtime_base().as_str()));
        assert_eq!(entry["context_length"], json!(model.ollama_context()));
        assert_eq!(entry["ollama_num_ctx"], json!(model.ollama_context()));
        assert_eq!(hermes["platform_toolsets"]["acp"], json!([browser]));
        let servers = hermes["mcp_servers"].as_object().unwrap();
        assert_eq!(servers.keys().collect::<Vec<_>>(), [&browser]);
    }

    #[test]
    fn overrides_reach_both_profiles() {
        let want = fixture().overridden;
        let settings = settings(&want.env);
        let pi = plain_pi(settings.model(), None).unwrap();
        let models: Value = serde_json::from_str(&pi.models_json).unwrap();
        let provider = &models["providers"][&pi_provider().name];
        assert_eq!(provider["baseUrl"], json!(want.base_url));
        assert_eq!(provider["models"][0]["id"], json!(want.model));
        assert_eq!(
            provider["models"][0]["contextWindow"],
            json!(want.pi_context)
        );
        let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
        assert_eq!(pi_settings["defaultModel"], json!(want.model));

        let hermes = parse_yaml(&plain_hermes(settings.model(), None).unwrap());
        let entry = &hermes["model"];
        assert_eq!(entry["default"], json!(want.model));
        assert_eq!(entry["base_url"], json!(want.base_url));
        assert_eq!(entry["context_length"], json!(want.hermes_context));
        assert_eq!(entry["ollama_num_ctx"], json!(want.hermes_context));
    }

    /// Repeated renders are identical, so a restart rewrites the same bytes.
    #[test]
    fn rendering_is_deterministic() {
        let settings = Settings::defaults();
        let tools = ToolEndpoint::fixture();
        assert_eq!(
            plain_pi(settings.model(), Some(&tools)).unwrap(),
            plain_pi(settings.model(), Some(&tools)).unwrap()
        );
        assert_eq!(
            plain_hermes(settings.model(), Some(&tools)).unwrap(),
            plain_hermes(settings.model(), Some(&tools)).unwrap()
        );
    }

    #[test]
    fn model_names_with_punctuation_round_trip() {
        for id in fixture().punctuated_models {
            let settings = Settings::resolve(&Environment::from_pairs([(
                crate::config::environment::name(crate::config::defaults::EnvTarget::Model),
                id.as_str(),
            )]))
            .unwrap();
            let pi = plain_pi(settings.model(), None).unwrap();
            let models: Value = serde_json::from_str(&pi.models_json).unwrap();
            let entry = &models["providers"][&pi_provider().name]["models"][0];
            assert_eq!(entry["id"], json!(id));
            // A custom model is never shown under the packaged model's label.
            assert_eq!(entry["name"], json!(id));
            let hermes = parse_yaml(&plain_hermes(settings.model(), None).unwrap());
            assert_eq!(hermes["model"]["default"], json!(id), "{id}");
        }
    }

    /// `PyYAML` reads YAML 1.1, where a bare `off` is false: string values must stay quoted.
    #[test]
    fn hermes_strings_stay_strings_for_yaml_1_1_readers() {
        let text = plain_hermes(Settings::defaults().model(), None).unwrap();
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("enabled:"))
            .unwrap();
        assert!(line.contains('"') || line.contains('\''), "{line}");
    }

    #[test]
    fn writes_the_tool_server_into_both_profiles() {
        let f = fixture().tool_server;
        let tools = ToolEndpoint::fixture();
        let settings = Settings::defaults();
        let pi = plain_pi(settings.model(), Some(&tools)).unwrap();
        let mut mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        let browser = launch(&[]).browser.name;
        let others = |servers: &mut Value| {
            let taken = servers.as_object_mut().unwrap().remove(&browser);
            assert!(taken.is_some(), "the browser server is beside it");
        };
        others(&mut mcp["mcpServers"]);
        assert_eq!(mcp, f.pi);
        let mut hermes = parse_yaml(&plain_hermes(settings.model(), Some(&tools)).unwrap());
        assert_eq!(hermes["platform_toolsets"]["acp"], f.hermes_acp);
        others(&mut hermes["mcp_servers"]);
        assert_eq!(hermes["mcp_servers"], f.hermes_mcp_servers);
    }

    /// Both runtimes name the browser server beside EVY's and start it.
    #[test]
    fn both_profiles_start_the_browser_server_beside_evys() {
        let tools = ToolEndpoint::fixture();
        let settings = Settings::defaults();
        let timing = settings.tools();
        let hook = fixture().hook;
        let on = launch(&[ToolGroup::Files, ToolGroup::Browser]);
        let server = &on.browser;
        let hermes =
            parse_yaml(&render_hermes(settings.model(), Some(&tools), &on, &timing).unwrap());
        let acp = hermes["platform_toolsets"]["acp"].as_array().unwrap();
        assert_eq!(acp.last().unwrap(), &json!(server.name));
        let entry = &hermes["mcp_servers"][&server.name];
        assert_eq!(entry["command"], json!(server.command));
        assert_eq!(entry["args"], json!(server.args));
        assert_eq!(entry["env"], json!(server.env));
        assert!(hermes["mcp_servers"][tools.server_name()].is_object());

        let pi = render_pi(settings.model(), Some(&tools), &on, &hook, None).unwrap();
        let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        let entry = &mcp["mcpServers"][&server.name];
        assert_eq!(entry["command"], json!(server.command));
        assert_eq!(entry["args"], json!(server.args));
        assert_eq!(entry["env"], json!(server.env));
        assert!(mcp["mcpServers"][tools.server_name()].is_object());
    }

    /// Each runtime shows the model the catalog's browser tools alone: Pi hides the server's
    /// tools but those, Hermes includes only those.
    #[test]
    fn both_profiles_show_only_the_browser_groups_tools() {
        let settings = Settings::defaults();
        let name = launch(&[]).browser.name;
        let kept = fixture().browser_tools;
        let pi = plain_pi(settings.model(), None).unwrap();
        let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        let entry = &mcp["mcpServers"][&name];
        assert_eq!(entry["exposure"], json!("hidden"));
        let direct = kept.iter().map(|tool| (tool.clone(), json!("direct")));
        assert_eq!(entry["toolExposure"], direct.collect::<Value>());

        let hermes = parse_yaml(&plain_hermes(settings.model(), None).unwrap());
        assert_eq!(
            hermes["mcp_servers"][&name]["tools"],
            json!({"include": kept})
        );
    }

    /// Every profile loads EVY's hook, whatever is on: Pi names the extension and discovers no
    /// other in its agent folder; Hermes enables EVY's plugin alone with a hook timeout above the
    /// check wait. The groups turn on the runtime's own tools.
    #[test]
    fn every_profile_loads_the_hook_and_the_groups_turn_on_the_tools() {
        let f = fixture();
        let tools = ToolEndpoint::fixture();
        let settings = Settings::defaults();
        let timing = settings.tools();
        let on = launch(&[ToolGroup::Files, ToolGroup::Browser]);
        for launch in [&launch(&[ToolGroup::Browser]), &on] {
            let pi = render_pi(settings.model(), Some(&tools), launch, &f.hook, None).unwrap();
            let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
            let extensions = pi_settings["extensions"].as_array().unwrap();
            assert_eq!(extensions.last().unwrap(), &json!(f.hook.to_str().unwrap()));
            assert!(
                extensions.contains(&json!("!extensions/**")),
                "{extensions:?}"
            );
            let hermes = parse_yaml(
                &render_hermes(settings.model(), Some(&tools), launch, &timing).unwrap(),
            );
            assert_eq!(
                hermes["plugins"]["enabled"],
                json!([native_tools::hermes_plugin()])
            );
            assert_eq!(
                hermes["plugins"]["hook_callback_timeout"],
                json!(hermes_hook_timeout(&timing))
            );
            assert_eq!(hermes[&native_tools::hermes().allowlist_key], json!([]));
        }
        let pi = render_pi(settings.model(), Some(&tools), &on, &f.hook, None).unwrap();
        let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
        assert_eq!(pi_settings["defaultTools"], f.native_tools.pi_default_tools);
        let hermes =
            parse_yaml(&render_hermes(settings.model(), Some(&tools), &on, &timing).unwrap());
        assert_eq!(
            hermes["platform_toolsets"]["acp"],
            f.native_tools.hermes_acp
        );
    }

    /// Hermes waits for the hook's answer through the body read and the decision,
    /// plus the reply margin.
    #[test]
    fn hermes_timeouts_outlast_the_check_wait() {
        let tools = Settings::defaults().tools();
        check_hermes_timeouts(&tools).unwrap();
        assert!(
            std::time::Duration::from_secs(hermes_hook_timeout(&tools))
                >= tools.body_wait + tools.check_wait + tools.reply_margin
        );
        let mut slower = tools;
        slower.body_wait += tools.body_wait;
        assert!(hermes_hook_timeout(&slower) > hermes_hook_timeout(&tools));
        let seconds = TEMPLATES.hermes["approvals"]["timeout"].as_u64().unwrap();
        let mut longer = tools;
        longer.check_wait = std::time::Duration::from_secs(seconds);
        assert!(check_hermes_timeouts(&longer).is_err());
        // A wait that, with the reply margin, is a hook timeout Hermes would refuse.
        let mut beyond = tools;
        beyond.check_wait =
            std::time::Duration::from_secs(native_tools::hermes_max_hook_timeout_s());
        let error = check_hermes_timeouts(&beyond).unwrap_err();
        assert!(format!("{error:#}").contains("maximum"), "{error:#}");
    }

    /// The display label and context windows are presentation: changing them keeps every
    /// identity, so cached sessions survive.
    #[test]
    fn identity_digests_survive_display_and_context_changes() {
        let defaults = Settings::defaults_for(Os::Macos);
        for env in &fixture().presentation_only {
            let changed = settings(env);
            assert_ne!(
                plain_pi(changed.model(), None).unwrap(),
                plain_pi(defaults.model(), None).unwrap(),
                "{env:?} should change the rendered profile"
            );
            for kind in RuntimeKind::ALL {
                assert_eq!(
                    identity(kind, changed.model()).digest(kind),
                    identity(kind, defaults.model()).digest(kind),
                    "{kind} {env:?}"
                );
            }
        }
    }

    #[test]
    fn another_model_changes_every_identity_digest() {
        let defaults = Settings::defaults_for(Os::Macos);
        let other = other_model();
        for kind in RuntimeKind::ALL {
            assert_ne!(
                identity(kind, other.model()).digest(kind),
                identity(kind, defaults.model()).digest(kind),
                "{kind}"
            );
        }
    }

    #[test]
    fn both_profiles_request_the_shared_reasoning_effort() {
        let f = fixture();
        for settings in [Settings::defaults(), other_model()] {
            assert_eq!(settings.model().reasoning_effort(), f.reasoning_effort);
            let pi = plain_pi(settings.model(), None).unwrap();
            let models: Value = serde_json::from_str(&pi.models_json).unwrap();
            let entry = &models["providers"][&pi_provider().name]["models"][0];
            assert_eq!(
                entry["samplingParams"]["reasoning_effort"],
                json!(f.reasoning_effort)
            );
            assert_eq!(
                entry["reasoning"],
                TEMPLATES.pi_models["providers"][&TEMPLATES.pi_provider]["models"][0]["reasoning"]
            );
            let hermes = parse_yaml(&plain_hermes(settings.model(), None).unwrap());
            assert_eq!(
                hermes["agent"]["reasoning_effort"],
                json!(f.reasoning_effort)
            );
        }
    }

    #[test]
    fn identities_follow_the_model_and_provider() {
        let defaults = Settings::defaults();
        let pi = identity(RuntimeKind::Pi, defaults.model());
        let hermes = identity(RuntimeKind::Hermes, defaults.model());
        assert_eq!(pi.model, hermes.model);
        assert_ne!(pi.provider, hermes.provider);
    }
}
