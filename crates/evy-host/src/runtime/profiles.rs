//! The managed runtime profiles, rendered from the native templates under `config/runtimes/`
//! plus the shared settings (model id, reasoning effort, runtime base URL, context) and this
//! launch's tool endpoint. Templates never hold a value the settings own; rendering is
//! structured (JSON and YAML trees, never text substitution), so any model name round-trips.
//!
//! With a native tool group on (an [`Activation`]), Pi's profile loads EVY's gate extension from
//! its sealed staged policy directory, and Hermes' profile adds the group's toolsets; Hermes' saved command
//! exceptions are emptied on every render either way.
//!
//! Lifecycle and file permissions stay with the adapters.

use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use data_encoding::HEXLOWER;
use serde_json::{Map, Value, json};

use crate::config::ModelSettings;
use crate::contracts::SESSIONS;
use crate::runtime::RuntimeKind;
use crate::runtime::policy::{self, Activation};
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
    pi_mcp: Value,
    pi_provider: String,
    pi_budget: PiBudget,
    hermes: Value,
    hermes_provider: String,
}

static TEMPLATES: LazyLock<Templates> =
    LazyLock::new(|| Templates::load().unwrap_or_else(|e| panic!("{e:#}")));

impl Templates {
    fn load() -> Result<Templates> {
        let pi_models: Value = serde_json::from_str(PI_MODELS_JSON)
            .context("parsing config/runtimes/pi/models.json")?;
        let pi_settings: Value = serde_json::from_str(PI_SETTINGS_JSON)
            .context("parsing config/runtimes/pi/settings.json")?;
        let pi_mcp: Value =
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
        if !pi_mcp.is_object() {
            bail!("pi/mcp.json must be an object (one server's fixed fields)");
        }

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
        if hermes.get("mcp_servers").is_some() {
            bail!("hermes/config.yaml: mcp_servers is written by EVY");
        }
        if hermes["approvals"]["mode"] != json!(policy::hermes_approvals_mode()) {
            bail!(
                "hermes/config.yaml: approvals.mode must be {}",
                policy::hermes_approvals_mode()
            );
        }
        if hermes["approvals"]["timeout"].as_u64().is_none() {
            bail!("hermes/config.yaml: approvals.timeout must be a number of seconds");
        }
        if hermes[policy::hermes_allowlist_key()] != json!([]) {
            bail!(
                "hermes/config.yaml: {} must be empty",
                policy::hermes_allowlist_key()
            );
        }
        if !pi_settings["extensions"].is_array() {
            bail!("pi/settings.json: extensions must be a list");
        }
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

/// Fields the shared settings own must not be in a template.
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
    /// What the store records: a digest of the versioned identity, never the identity itself.
    pub fn digest(&self, kind: RuntimeKind) -> String {
        use sha2::{Digest as _, Sha256};
        let versioned = json!({
            "version": SESSIONS.identity_version,
            "runtime": kind,
            "model": self.model,
            "provider": self.provider,
        });
        HEXLOWER.encode(&Sha256::digest(versioned.to_string().as_bytes()))
    }
}

/// The identity a runtime had before identities were recorded (`config/contracts/sessions.json`).
pub fn legacy_identity(kind: RuntimeKind) -> RuntimeIdentity {
    let legacy = &SESSIONS.legacy_identity[&kind];
    RuntimeIdentity {
        model: legacy.model.clone(),
        provider: legacy.provider.clone(),
    }
}

/// The local settings key holding a runtime's identity digest.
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
pub struct PiProfile {
    pub models_json: String,
    pub settings_json: String,
    /// Holds this launch's credential: written owner-only.
    pub mcp_json: String,
    pub system_md: &'static str,
}

/// Hermes' own approval timeout must outlast EVY's wait for a decision, or Hermes would give up
/// on a question EVY is still asking the owner.
pub(crate) fn check_hermes_approvals(prepare_wait: std::time::Duration) -> Result<()> {
    let seconds = TEMPLATES.hermes["approvals"]["timeout"]
        .as_u64()
        .expect("checked at load");
    if std::time::Duration::from_secs(seconds) <= prepare_wait {
        bail!(
            "hermes/config.yaml: approvals.timeout ({seconds} s) must be longer than EVY's \
             approval timeout plus grace ({} ms)",
            prepare_wait.as_millis()
        );
    }
    Ok(())
}

pub(crate) fn render_pi(
    model: &ModelSettings,
    tools: Option<&ToolEndpoint>,
    gate: Option<&Activation>,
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
    if let Some(gate) = gate {
        // `defaultTools` stays empty: the extension activates the enabled tools itself, after its
        // hook is in place.
        settings["extensions"]
            .as_array_mut()
            .expect("checked at load")
            .push(json!(gate.policy.source().to_string_lossy()));
    }

    let servers: Map<String, Value> = tools
        .map(|tools| {
            let mut server = t.pi_mcp.clone();
            server["url"] = json!(tools.url());
            server["headers"] = json!({"Authorization": tools.authorization()});
            (tools.server_name().to_owned(), server)
        })
        .into_iter()
        .collect();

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
    gate: Option<&Activation>,
) -> Result<String> {
    let mut config = TEMPLATES.hermes.clone();
    // A saved "always allow" never survives a start (the template's list is empty).
    config[policy::hermes_allowlist_key()] = json!([]);
    if let Some(gate) = gate {
        let acp = config["platform_toolsets"]["acp"]
            .as_array_mut()
            .expect("checked at load");
        acp.extend(
            policy::hermes_toolsets(&gate.groups)
                .into_iter()
                .map(Value::from),
        );
    }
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
    // The browser's own MCP server, only with an activated gate: Hermes starts it, and the gate
    // asks before each of its tools.
    if let Some(server) = gate.and_then(|g| g.browser.as_ref()) {
        config["platform_toolsets"]["acp"]
            .as_array_mut()
            .expect("checked at load")
            .push(json!(server.name));
        if !config["mcp_servers"].is_object() {
            config["mcp_servers"] = json!({});
        }
        config["mcp_servers"][&server.name] = json!({
            "command": server.command,
            "args": server.args,
            "env": server.env,
        });
    }
    serde_saphyr::to_string(&config).context("writing the Hermes profile")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Environment, Os, Settings};

    #[derive(serde::Deserialize)]
    struct Case {
        env: std::collections::BTreeMap<String, String>,
        pi_models: Value,
        pi_settings: Value,
        hermes: Value,
    }

    #[derive(serde::Deserialize)]
    struct ToolCase {
        pi: Value,
        hermes_acp: Value,
        hermes_mcp_servers: Value,
    }

    #[derive(serde::Deserialize)]
    struct NativeCase {
        hermes_acp: Value,
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        native_tools: NativeCase,
        default: Case,
        overridden: Case,
        punctuated_models: Vec<String>,
        tool_server: ToolCase,
        /// A model other than the packaged one.
        other_model: String,
        /// The effort both profiles request on packaged settings.
        reasoning_effort: String,
        /// Context overrides that change rendered profiles but never a runtime's identity.
        presentation_only: Vec<std::collections::BTreeMap<String, String>>,
        /// The digest each runtime records for its packaged identity.
        identity_digests: std::collections::BTreeMap<String, String>,
        legacy_identity_digests: std::collections::BTreeMap<String, String>,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/profiles.json"
        ))
        .unwrap()
    }

    /// Recorded profiles name the macOS model, so render them for that OS on either platform.
    fn settings(env: &std::collections::BTreeMap<String, String>) -> Settings {
        Settings::resolve_for(Os::Macos, &Environment::from_pairs(env)).unwrap()
    }

    fn parse_yaml(text: &str) -> Value {
        serde_saphyr::from_str(text).unwrap()
    }

    #[test]
    fn templates_load_and_own_no_shared_fields() {
        Templates::load().unwrap();
        assert!(pi_budget().max_output > 0);
        assert!(!pi_provider().api.is_empty());
    }

    #[test]
    fn renders_the_default_and_overridden_profiles() {
        let f = fixture();
        for case in [f.default, f.overridden] {
            let settings = settings(&case.env);
            let pi = render_pi(settings.model(), None, None).unwrap();
            let models: Value = serde_json::from_str(&pi.models_json).unwrap();
            let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
            assert_eq!(models, case.pi_models, "{:?}", case.env);
            assert_eq!(pi_settings, case.pi_settings, "{:?}", case.env);
            let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
            assert_eq!(mcp, json!({"mcpServers": {}}));
            let hermes = render_hermes(settings.model(), None, None).unwrap();
            assert_eq!(parse_yaml(&hermes), case.hermes, "{:?}", case.env);
        }
    }

    /// Repeated renders are identical, so a restart rewrites the same bytes.
    #[test]
    fn rendering_is_deterministic() {
        let settings = Settings::defaults();
        let tools = ToolEndpoint::fixture();
        assert_eq!(
            render_pi(settings.model(), Some(&tools), None).unwrap(),
            render_pi(settings.model(), Some(&tools), None).unwrap()
        );
        assert_eq!(
            render_hermes(settings.model(), Some(&tools), None).unwrap(),
            render_hermes(settings.model(), Some(&tools), None).unwrap()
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
            let pi = render_pi(settings.model(), None, None).unwrap();
            let models: Value = serde_json::from_str(&pi.models_json).unwrap();
            let entry = &models["providers"][&pi_provider().name]["models"][0];
            assert_eq!(entry["id"], json!(id));
            // A custom model is never shown under the packaged model's label.
            assert_eq!(entry["name"], json!(id));
            let hermes = parse_yaml(&render_hermes(settings.model(), None, None).unwrap());
            assert_eq!(hermes["model"]["default"], json!(id), "{id}");
        }
    }

    /// `PyYAML` reads YAML 1.1, where a bare `off` is false: string values must stay quoted.
    #[test]
    fn hermes_strings_stay_strings_for_yaml_1_1_readers() {
        let text = render_hermes(Settings::defaults().model(), None, None).unwrap();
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
        let pi = render_pi(settings.model(), Some(&tools), None).unwrap();
        let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        assert_eq!(mcp, f.pi);
        let hermes = parse_yaml(&render_hermes(settings.model(), Some(&tools), None).unwrap());
        assert_eq!(hermes["platform_toolsets"]["acp"], f.hermes_acp);
        assert_eq!(hermes["mcp_servers"], f.hermes_mcp_servers);
    }

    /// With the browser group on, Hermes names the browser's server beside EVY's and starts it;
    /// Pi's profile does not name it (Pi's gate registers it), so without a gate neither runtime
    /// starts a browser server.
    #[test]
    fn the_browser_server_is_named_only_with_a_gate() {
        let tools = ToolEndpoint::fixture();
        let settings = Settings::defaults();
        let dir = tempfile::tempdir().unwrap();
        let layout = crate::config::DataLayout::new(dir.path());
        let server = crate::runtime::browser::fixture_server(dir.path());
        let gate = |kind| Activation {
            policy: policy::staged(&layout, kind),
            groups: vec![policy::ToolGroup::Files, policy::ToolGroup::Browser],
            browser: Some(server.clone()),
        };
        let hermes = render_hermes(
            settings.model(),
            Some(&tools),
            Some(&gate(RuntimeKind::Hermes)),
        )
        .unwrap();
        let hermes = parse_yaml(&hermes);
        let acp = hermes["platform_toolsets"]["acp"].as_array().unwrap();
        assert_eq!(acp.last().unwrap(), &json!(server.name));
        let entry = &hermes["mcp_servers"][&server.name];
        assert_eq!(entry["command"], json!(server.command));
        assert_eq!(entry["args"], json!(server.args));
        assert_eq!(entry["env"], json!(server.env));
        assert!(hermes["mcp_servers"][tools.server_name()].is_object());
        let plain = parse_yaml(&render_hermes(settings.model(), Some(&tools), None).unwrap());
        assert!(plain["mcp_servers"].get(&server.name).is_none());
        assert!(
            !plain["platform_toolsets"]["acp"]
                .as_array()
                .unwrap()
                .contains(&json!(server.name))
        );
        let pi = render_pi(settings.model(), Some(&tools), Some(&gate(RuntimeKind::Pi))).unwrap();
        assert!(!pi.mcp_json.contains(&server.name));
        assert!(!pi.settings_json.contains(&server.name));
    }

    /// With the files group on, Pi loads the gate from its staged path (and still names no
    /// default tool), and Hermes enables the file toolset before EVY's server.
    #[test]
    fn a_gate_adds_the_extension_and_the_toolsets() {
        let f = fixture().native_tools;
        let tools = ToolEndpoint::fixture();
        let settings = Settings::defaults();
        let dir = tempfile::tempdir().unwrap();
        let layout = crate::config::DataLayout::new(dir.path());
        let gate = |kind| Activation {
            policy: policy::staged(&layout, kind),
            groups: vec![policy::ToolGroup::Files],
            browser: None,
        };
        let pi = render_pi(settings.model(), Some(&tools), Some(&gate(RuntimeKind::Pi))).unwrap();
        let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
        let extensions = pi_settings["extensions"].as_array().unwrap();
        let source = gate(RuntimeKind::Pi).policy.source();
        assert_eq!(extensions.last().unwrap(), &json!(source.to_str().unwrap()));
        assert_eq!(pi_settings["defaultTools"], json!([]));
        let plain = render_pi(settings.model(), Some(&tools), None).unwrap();
        assert_eq!(plain.mcp_json, pi.mcp_json);

        let hermes = parse_yaml(
            &render_hermes(
                settings.model(),
                Some(&tools),
                Some(&gate(RuntimeKind::Hermes)),
            )
            .unwrap(),
        );
        assert_eq!(hermes["platform_toolsets"]["acp"], f.hermes_acp);
        assert_eq!(hermes[policy::hermes_allowlist_key()], json!([]));
    }

    /// Hermes' own question must outlast EVY's wait for the owner.
    #[test]
    fn hermes_approvals_outlast_the_approval_deadline() {
        let wait = Settings::defaults().tools().prepare_wait;
        check_hermes_approvals(wait).unwrap();
        let seconds = TEMPLATES.hermes["approvals"]["timeout"].as_u64().unwrap();
        let longer = std::time::Duration::from_secs(seconds);
        assert!(check_hermes_approvals(longer).is_err());
    }

    /// Sessions created before identity tracking belong to the original model.
    #[test]
    fn legacy_sessions_are_distinct_from_the_packaged_model() {
        let legacy = fixture().legacy_identity_digests;
        let defaults = Settings::defaults();
        for kind in RuntimeKind::ALL {
            let digest = legacy_identity(kind).digest(kind);
            assert_eq!(digest, legacy[kind.as_str()], "{kind}");
            assert_ne!(identity(kind, defaults.model()).digest(kind), digest);
        }
    }

    /// Stored identity digests never drift, or every cached session would be discarded.
    /// The recorded digests are the macOS model.
    #[test]
    fn identity_digests_match_the_recorded_values() {
        let want = fixture().identity_digests;
        let defaults = Settings::defaults_for(Os::Macos);
        for kind in RuntimeKind::ALL {
            let digest = identity(kind, defaults.model()).digest(kind);
            assert_eq!(digest, want[kind.as_str()], "{kind}");
        }
    }

    /// The display label and context windows are presentation: changing them keeps every
    /// recorded identity, so cached sessions survive.
    #[test]
    fn identity_digests_survive_display_and_context_changes() {
        let f = fixture();
        for env in &f.presentation_only {
            let changed = settings(env);
            assert_ne!(
                render_pi(changed.model(), None, None).unwrap(),
                render_pi(Settings::defaults_for(Os::Macos).model(), None, None).unwrap(),
                "{env:?} should change the rendered profile"
            );
            for kind in RuntimeKind::ALL {
                let digest = identity(kind, changed.model()).digest(kind);
                assert_eq!(digest, f.identity_digests[kind.as_str()], "{kind} {env:?}");
            }
        }
    }

    /// Pi and Hermes request the same reasoning effort, for the packaged and any other model,
    /// and Pi's own reasoning capability flag stays as its template sets it.
    #[test]
    fn both_profiles_request_the_shared_reasoning_effort() {
        let f = fixture();
        let other = std::collections::BTreeMap::from([(
            crate::config::environment::name(crate::config::defaults::EnvTarget::Model).to_owned(),
            f.other_model.clone(),
        )]);
        for settings in [Settings::defaults(), settings(&other)] {
            assert_eq!(settings.model().reasoning_effort(), f.reasoning_effort);
            let pi = render_pi(settings.model(), None, None).unwrap();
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
            let hermes = parse_yaml(&render_hermes(settings.model(), None, None).unwrap());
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
