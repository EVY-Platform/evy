//! The managed runtime profiles, rendered from the native templates under `config/runtimes/`
//! plus the shared settings (model id, reasoning effort, runtime base URL, context) and this
//! launch's tool endpoint. Templates never hold a value the settings own; rendering is
//! structured (JSON and YAML trees, never text substitution), so any model name round-trips.
//!
//! Every profile loads EVY's hook ([`native_tools`]): Pi's settings name the extension and keep
//! Pi from discovering any other in its agent folder, Hermes' config enables the plugin with a
//! hook timeout that outlasts EVY's wait for a decision. The enabled tool groups turn on the
//! runtime's own tools (Pi's `defaultTools`, Hermes' ACP toolsets), and the browser's MCP server
//! is always named beside EVY's.
//!
//! What is rendered is a new profile. Of one that exists, EVY sets only the values the rules name
//! (`config/runtimes/profile-rules.json`); the model the agent runs is read from it ([`binding`]
//! is what a new one names). `profile_files.rs` applies the rules.

pub(crate) mod google;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail};
use evy_contracts::answers::Layer;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::{SESSIONS, embedded};
use serde_json::{Map, Value, json};

use crate::config::claude::CLAUDE;
use crate::config::defaults::EnvTarget;
use crate::config::{ModelSettings, ToolSettings, environment};
use crate::digest::sha256_hex;
use crate::runtime::browser::LaunchGroups;
use crate::runtime::endpoints::ToolEndpoint;
use crate::runtime::native_tools;
use crate::runtime::profile_files::FileRules;

pub(crate) const PI_MODELS_JSON: &str = include_str!("../../../../config/runtimes/pi/models.json");
pub(crate) const PI_SETTINGS_JSON: &str =
    include_str!("../../../../config/runtimes/pi/settings.json");
pub(crate) const PI_MCP_JSON: &str =
    include_str!("../../../../config/runtimes/pi/mcp-adapter.json");
/// Its Claude Code runs with neither the owner's settings nor their hooks, and says to Claude only
/// what Pi says.
pub(crate) const PI_CLAUDE_BRIDGE_JSON: &str =
    include_str!("../../../../config/runtimes/pi/claude-bridge.json");
pub const PI_SYSTEM_MD: &str = include_str!("../../../../config/runtimes/pi/SYSTEM.md");
pub(crate) const HERMES_CONFIG_YAML: &str =
    include_str!("../../../../config/runtimes/hermes/config.yaml");

const PROFILE_RULES_JSON: &str = include_str!("../../../../config/runtimes/profile-rules.json");

/// What EVY owns in each file of the profiles (`config/runtimes/profile-rules.json`).
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileRules {
    pub pi: PiRules,
    pub hermes: HermesRules,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PiRules {
    pub models: FileRules,
    pub settings: FileRules,
    pub mcp: FileRules,
    /// The file of the MCP client that is part of Pi, which EVY turns off: EVY's servers leave it.
    pub builtin_mcp: FileRules,
    /// Written only for a Pi that chats with Claude.
    pub claude_bridge: FileRules,
    pub system_prompt: FileRules,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HermesRules {
    pub config: FileRules,
    pub env: FileRules,
}

pub(crate) static PROFILE_RULES: LazyLock<ProfileRules> =
    LazyLock::new(|| embedded("config/runtimes/profile-rules.json", PROFILE_RULES_JSON));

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

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PiMcp {
    /// How `pi-mcp-adapter` works for every server.
    settings: Map<String, Value>,
    /// What each server's entry has besides where the server is.
    server: Map<String, Value>,
    /// What the browser's has besides that.
    browser: Map<String, Value>,
}

impl PiMcp {
    /// The entry of a server. The model sees only `tools`, when there are any.
    fn server(&self, tools: &[String]) -> Value {
        let mut server = Value::Object(self.server.clone());
        if !tools.is_empty() {
            server["includeTools"] = json!(tools);
        }
        server
    }
}

static TEMPLATES: LazyLock<Templates> =
    LazyLock::new(|| Templates::load().unwrap_or_else(|e| panic!("{e:#}")));

impl Templates {
    fn load() -> Result<Templates> {
        let pi_models: Value = serde_json::from_str(PI_MODELS_JSON)
            .context("parsing config/runtimes/pi/models.json")?;
        let pi_settings: Value = serde_json::from_str(PI_SETTINGS_JSON)
            .context("parsing config/runtimes/pi/settings.json")?;
        let pi_mcp: PiMcp = serde_json::from_str(PI_MCP_JSON)
            .context("parsing config/runtimes/pi/mcp-adapter.json")?;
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

/// The setting that records which model a runtime's cached sessions are for.
pub fn identity_key(kind: RuntimeKind) -> String {
    format!("{}{}", SESSIONS.identity_setting_prefix, kind.as_str())
}

/// What the store records of the model `kind`'s cached sessions are for: a digest, never the
/// binding itself.
pub fn identity_digest(kind: RuntimeKind, binding: &ModelBinding) -> String {
    let identity = json!({"runtime": kind, "binding": binding});
    sha256_hex(identity.to_string().as_bytes())
}

/// The binding of a profile as EVY writes a new one from its settings.
pub fn binding(kind: RuntimeKind, model: &ModelSettings) -> ModelBinding {
    if chats_with_claude(model) {
        return claude_binding(kind, model.layers().claude_model());
    }
    let (provider, context) = match kind {
        RuntimeKind::Pi => (&TEMPLATES.pi_provider, model.pi_context()),
        RuntimeKind::Hermes => (&TEMPLATES.hermes_provider, model.ollama_context()),
    };
    ModelBinding {
        provider: provider.clone(),
        model: model.id().to_owned(),
        address: Some(model.runtime_base().as_str().to_owned()),
        context: Some(context),
    }
}

/// Whether the agents chat with Claude in place of the local model.
pub(crate) fn chats_with_claude(model: &ModelSettings) -> bool {
    model.layers().is_claude(Layer::Chat)
}

/// What `kind` calls the provider of Claude. Each knows its address and the model's context itself.
fn claude_provider(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => &CLAUDE.pi.provider,
        RuntimeKind::Hermes => &CLAUDE.hermes.provider,
    }
}

fn claude_binding(kind: RuntimeKind, model: &str) -> ModelBinding {
    ModelBinding {
        provider: claude_provider(kind).to_owned(),
        model: model.to_owned(),
        address: None,
        context: None,
    }
}

/// What Pi's profile says of the model Pi runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiModel {
    pub binding: ModelBinding,
    /// The protocol, which Pi writes in its session files.
    pub api: String,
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
/// refuses a hook timeout above its maximum. `approvals` is `approvals.timeout` in `file`.
fn check_hermes_timeouts(file: &str, approvals: &Value, tools: &ToolSettings) -> Result<()> {
    let hook = hermes_hook_timeout(tools);
    if hook > native_tools::hermes_max_hook_timeout_s() {
        bail!(
            "plugins.hook_callback_timeout ({hook} s: tools.body_wait_ms, EVY's wait for a \
             decision and the reply margin) is above Hermes' maximum of {} s",
            native_tools::hermes_max_hook_timeout_s()
        );
    }
    let hook = json!(hook);
    for (what, seconds, wait) in [
        ("plugins.hook_callback_timeout", &hook, before_answer(tools)),
        ("approvals.timeout", approvals, tools.check_wait),
    ] {
        let outlasts = (seconds.as_f64()).is_some_and(|seconds| seconds > wait.as_secs_f64());
        if !outlasts {
            bail!(
                "{file}: {what} ({seconds} s) must be longer than EVY's wait before it answers \
                 ({} ms)",
                wait.as_millis()
            );
        }
    }
    Ok(())
}

/// What EVY needs of Hermes' profile, before the `config.yaml` at `path` is written. Returns the
/// model it names.
pub(crate) fn check_hermes_profile(
    path: &Path,
    config: &Value,
    tools: &ToolSettings,
) -> Result<ModelBinding> {
    let (path, approvals) = (path.display().to_string(), &config["approvals"]["timeout"]);
    check_hermes_timeouts(&path, approvals, tools)?;
    let model = &config["model"];
    let name = |key: &str| {
        let name = model[key].as_str().map(str::to_owned);
        name.with_context(|| format!("{path}: model.{key} must be a name"))
    };
    Ok(ModelBinding {
        provider: name("provider")?,
        model: name("default")?,
        address: model["base_url"].as_str().map(str::to_owned),
        context: model["context_length"].as_u64(),
    })
}

/// What Hermes needs of the settings, checked when it starts.
pub(crate) fn check_hermes_settings(model: &ModelSettings, tools: &ToolSettings) -> Result<()> {
    if model.ollama_context() < model.hermes_minimum() {
        bail!(
            "the Ollama context of {} tokens is below the {} tokens Hermes requires (check {})",
            model.ollama_context(),
            model.hermes_minimum(),
            environment::name(EnvTarget::OllamaContextLength)
        );
    }
    let approvals = &TEMPLATES.hermes["approvals"]["timeout"];
    check_hermes_timeouts("hermes/config.yaml", approvals, tools)
}

/// What Pi needs of the settings, checked when it starts.
pub(crate) fn check_pi_settings(model: &ModelSettings) -> Result<()> {
    check_pi_context(model).map_err(|e| {
        anyhow!(
            "{e:#} (check {} and {})",
            environment::name(EnvTarget::OllamaContextLength),
            environment::name(EnvTarget::PiContextLength)
        )
    })
}

fn check_pi_context(model: &ModelSettings) -> Result<()> {
    let context = model.pi_context();
    if context > model.ollama_context() {
        bail!(
            "Pi's context of {context} tokens exceeds the {} tokens Ollama serves",
            model.ollama_context()
        );
    }
    check_pi_budget(pi_budget(), context)
}

fn check_pi_budget(budget: PiBudget, context: u64) -> Result<()> {
    if budget.max_output >= context {
        bail!(
            "Pi's output limit of {} tokens does not fit its {context}-token context",
            budget.max_output
        );
    }
    let kept = budget
        .reserve
        .checked_add(budget.keep_recent)
        .ok_or_else(|| anyhow!("Pi's compaction budgets overflow"))?;
    if kept >= context {
        bail!(
            "Pi's compaction reserve and retained tokens ({kept}) leave no room for input in its {context}-token context"
        );
    }
    Ok(())
}

/// What EVY needs of Pi's profile, before `models.json` and `settings.json`, each with its path,
/// are written. Returns the model they select. `claude`: I chose Claude for the chat, whose provider
/// is an extension and so is not in `models.json`.
pub(crate) fn check_pi_profile(
    claude: bool,
    models: (&Path, &Value),
    settings: (&Path, &Value),
) -> Result<PiModel> {
    let ((models_path, models), (settings_path, settings)) = (models, settings);
    let [provider, id] = ["defaultProvider", "defaultModel"].map(|key| &settings[key]);
    if claude
        && provider == claude_provider(RuntimeKind::Pi)
        && let Some(id) = id.as_str()
    {
        return Ok(PiModel {
            binding: claude_binding(RuntimeKind::Pi, id),
            api: CLAUDE.pi.api.clone(),
        });
    }
    let selected = provider.as_str().zip(id.as_str()).and_then(|(name, id)| {
        let provider = models.get("providers")?.get(name)?;
        let mut entries = provider.get("models")?.as_array()?.iter();
        Some((name, id, provider, entries.find(|entry| entry["id"] == id)?))
    });
    let Some((name, id, provider, entry)) = selected else {
        let shown = |value: &Value| value.as_str().map_or(value.to_string(), str::to_owned);
        bail!(
            "Pi's settings.json selects {}/{}, which models.json does not define.",
            shown(provider),
            shown(id)
        );
    };
    let tokens = |path: &Path, at: &Value, key: &str| {
        (at[key].as_u64())
            .with_context(|| format!("{}: {key} must be a token count", path.display()))
    };
    let compaction = &settings["compaction"];
    let budget = PiBudget {
        max_output: tokens(models_path, entry, "maxTokens")?,
        reserve: tokens(settings_path, compaction, "reserveTokens")?,
        keep_recent: tokens(settings_path, compaction, "keepRecentTokens")?,
    };
    let context = tokens(models_path, entry, "contextWindow")?;
    check_pi_budget(budget, context).with_context(|| {
        let (models, settings) = (models_path.display(), settings_path.display());
        format!("{models} and {settings}")
    })?;
    // A model may name its own in place of its provider's.
    let of_either = |key: &str| {
        let value = entry[key].as_str().or_else(|| provider[key].as_str());
        value.map(str::to_owned)
    };
    Ok(PiModel {
        binding: ModelBinding {
            provider: name.to_owned(),
            model: id.to_owned(),
            address: of_either("baseUrl"),
            context: Some(context),
        },
        api: of_either("api")
            .with_context(|| format!("{}: {name}/{id} needs an api", models_path.display()))?,
    })
}

/// Pi's `models.json` with EVY's model.
pub(crate) fn pi_models(model: &ModelSettings) -> Value {
    let t = &*TEMPLATES;
    let mut models = t.pi_models.clone();
    let provider = &mut models["providers"][&t.pi_provider];
    provider["baseUrl"] = json!(model.runtime_base().as_str());
    let entry = &mut provider["models"][0];
    entry["id"] = json!(model.id());
    entry["name"] = json!(model.label());
    entry["contextWindow"] = json!(model.pi_context());
    entry["samplingParams"] = json!({"reasoning_effort": model.reasoning_effort()});
    models
}

/// Pi's `settings.json` with EVY's model, and nothing of a launch.
pub(crate) fn pi_settings(model: &ModelSettings) -> Value {
    let t = &*TEMPLATES;
    let mut settings = t.pi_settings.clone();
    let binding = binding(RuntimeKind::Pi, model);
    settings["defaultProvider"] = json!(binding.provider);
    settings["defaultModel"] = json!(binding.model);
    settings
}

/// What the server `name` is called in Pi's profile, so that Pi names its tools as every runtime does
/// ([`mcp_tool_name`](evy_contracts::runtime_names::mcp_tool_name)).
///
/// WORKAROUND(docs/upstream/pi-mcp-adapter.md): the adapter keeps a `-` of the server's name, and puts
/// one `_` between that name and the tool's.
pub(crate) fn pi_server_name(name: &str) -> String {
    format!("{}_", name.replace('-', "_"))
}

/// The servers of `mcp`, the settings of `pi-mcp-adapter`, whose tools the model sees, as its
/// `MCP_DIRECT_TOOLS` names them. The variable says no more than the settings do, but with it a
/// session waits for these tools before its first turn.
pub(crate) fn direct_tools(mcp: &Value) -> String {
    let servers = mcp["mcpServers"].as_object().into_iter().flatten();
    let selected = servers.flat_map(|(name, server)| match &server["directTools"] {
        _ if server["disabled"] == true => Vec::new(),
        Value::Bool(true) => vec![name.clone()],
        Value::Array(tools) => (tools.iter().filter_map(Value::as_str))
            .map(|tool| format!("{name}/{tool}"))
            .collect(),
        _ => Vec::new(),
    });
    selected.collect::<Vec<_>>().join(",")
}

/// EVY's copy of Pi's profile for this launch, as [`render_hermes`] is of Hermes'. `extensions` are
/// those EVY has Pi load.
/// `command_prefix` is `None` until a launch has one: no Pi runs on that profile.
pub(crate) fn render_pi(
    model: &ModelSettings,
    tools: Option<&ToolEndpoint>,
    launch: &LaunchGroups,
    extensions: &[PathBuf],
    command_prefix: Option<&str>,
) -> Result<PiProfile> {
    let t = &*TEMPLATES;
    let mut settings = pi_settings(model);
    settings["defaultTools"] = json!(native_tools::builtin_tools(RuntimeKind::Pi, &launch.groups));
    settings["extensions"]
        .as_array_mut()
        .expect("checked at load")
        .extend(extensions.iter().map(|path| json!(path.to_string_lossy())));
    if let Some(prefix) = command_prefix {
        settings[native_tools::pi_command_setting()] = json!(prefix);
    }

    let mut servers: Map<String, Value> = tools
        .map(|tools| {
            let mut server = t.pi_mcp.server(&[]);
            server["url"] = json!(tools.url());
            server["headers"] = json!({"Authorization": tools.authorization()});
            (pi_server_name(tools.server_name()), server)
        })
        .into_iter()
        .collect();
    if launch.google {
        servers.extend(tools.map_or_default(google::pi_servers));
    }
    if let Some(browser) = launch.browser.server() {
        let mut server = t.pi_mcp.server(&browser.tools);
        for (key, value) in &t.pi_mcp.browser {
            server[key] = value.clone();
        }
        server["command"] = json!(browser.command);
        server["args"] = json!(browser.args);
        server["env"] = json!(browser.env);
        servers.insert(pi_server_name(&browser.name), server);
    }

    Ok(PiProfile {
        models_json: serde_json::to_string_pretty(&pi_models(model))?,
        settings_json: serde_json::to_string_pretty(&settings)?,
        mcp_json: serde_json::to_string_pretty(
            &json!({"settings": t.pi_mcp.settings, "mcpServers": servers}),
        )?,
        system_md: PI_SYSTEM_MD,
    })
}

/// Hermes' `config.yaml` with EVY's model, and nothing of a launch.
pub(crate) fn hermes_config(model: &ModelSettings) -> Value {
    let mut config = TEMPLATES.hermes.clone();
    let binding = binding(RuntimeKind::Hermes, model);
    let m = &mut config["model"];
    m["provider"] = json!(binding.provider);
    m["default"] = json!(binding.model);
    if let Some(address) = binding.address {
        m["base_url"] = json!(address);
    }
    if let Some(context) = binding.context {
        m["context_length"] = json!(context);
        m["ollama_num_ctx"] = json!(context);
    }
    config["agent"]["reasoning_effort"] = json!(model.reasoning_effort());
    if chats_with_claude(model) {
        // Hermes would refresh a login it borrowed from Claude Code, which could sign me out there.
        config["auth"]["adopt_external_logins"] = json!(false);
    }
    config
}

/// EVY's copy of Hermes' `profiles/<profile>/config.yaml` for this launch: a new profile as it is,
/// and for one that exists the values EVY sets at every launch.
pub(crate) fn render_hermes(
    model: &ModelSettings,
    tools: Option<&ToolEndpoint>,
    launch: &LaunchGroups,
    timing: &ToolSettings,
) -> Result<String> {
    let mut config = hermes_config(model);
    // A saved "always allow" never survives a launch: the rules set this list whole.
    config[&native_tools::hermes().allowlist_key] = json!([]);
    // A plugin the owner enabled stays beside EVY's. Hermes skips one that fails to import, and
    // the attach is what proves that EVY's loaded.
    config["plugins"] = json!({
        "enabled": [native_tools::hermes_plugin()],
        "hook_callback_timeout": hermes_hook_timeout(timing),
    });
    config["platform_toolsets"]["acp"]
        .as_array_mut()
        .expect("checked at load")
        .extend(
            native_tools::hermes_toolsets(&launch.groups, launch.os)
                .into_iter()
                .map(Value::from),
        );
    if let Some(tools) = tools {
        let name = tools.server_name();
        // The ACP toolset must name the server, or Hermes hides its tools from the model.
        config["platform_toolsets"]["acp"]
            .as_array_mut()
            .expect("checked at load")
            .push(json!(name));
        // The address and the token are other ones at every start of the host, so they are in the
        // profile's `.env` ([`hermes_env`]) and this file stays the same.
        let names = &native_tools::hermes().tools_env;
        config["mcp_servers"] = json!({name: {
            "url": format!("${{{}}}", names.url),
            "headers": {"Authorization": format!("${{{}}}", names.authorization)},
        }});
    }
    if launch.google && tools.is_some() {
        let google = hermes_google(true, timing);
        for (name, server) in google["mcp_servers"].as_object().into_iter().flatten() {
            config["mcp_servers"][name] = server.clone();
        }
        let toolsets = google["platform_toolsets"]["acp"].as_array().cloned();
        config["platform_toolsets"]["acp"]
            .as_array_mut()
            .expect("checked at load")
            .extend(toolsets.into_iter().flatten());
    }
    // The browser's own MCP server: Hermes starts it, and the hook asks before each of its tools.
    if let Some(server) = launch.browser.server() {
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
    }
    serde_saphyr::to_string(&config).context("writing the Hermes profile")
}

/// Google's part of Hermes' `config.yaml`, or that it has none.
pub(crate) fn hermes_google(connected: bool, timing: &ToolSettings) -> Value {
    let mut servers = Map::new();
    if connected {
        servers = google::hermes_servers(hermes_hook_timeout(timing));
    }
    let toolsets: Vec<&String> = servers.keys().collect();
    json!({"platform_toolsets": {"acp": toolsets}, "mcp_servers": servers})
}

/// EVY's lines of the `.env` beside it: what its entry of EVY's tool server refers to. The gateway
/// serves the profile among others, so the profile inherits none of it from the launch.
pub(crate) fn hermes_env(tools: Option<&ToolEndpoint>) -> String {
    let names = &native_tools::hermes().tools_env;
    tools.map_or_default(|tools| {
        format!(
            "{}={}\n{}={}\n",
            names.url,
            tools.url(),
            names.authorization,
            tools.authorization()
        )
    })
}

#[cfg(test)]
mod tests;
