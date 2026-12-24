use super::*;
use crate::config::{Environment, Settings};
use evy_contracts::os::Os;
use evy_contracts::runtime_names::ToolGroup;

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
        "../../../../../config/fixtures/host/profiles.json"
    ))
    .unwrap()
}

/// Resolved for one OS, so the packaged model is the same on every test platform.
fn settings(env: &std::collections::BTreeMap<String, String>) -> Settings {
    Settings::resolve_for(Os::Macos, &Environment::from_pairs(env)).unwrap()
}

/// The packaged settings with only the model changed.
fn other_model() -> Settings {
    let name = environment::name(EnvTarget::Model);
    settings(&std::collections::BTreeMap::from([(
        name.to_owned(),
        fixture().other_model,
    )]))
}

fn parse_yaml(text: &str) -> Value {
    serde_saphyr::from_str(text).unwrap()
}

fn launch(groups: &[ToolGroup]) -> LaunchGroups {
    LaunchGroups {
        groups: groups.to_vec(),
        browser: crate::runtime::browser::fixture_server(std::path::Path::new("installs")),
    }
}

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
fn both_profiles_name_their_provider_and_the_browser_alone() {
    let settings = Settings::defaults();
    let model = settings.model();
    let pi = plain_pi(model, None).unwrap();
    let models: Value = serde_json::from_str(&pi.models_json).unwrap();
    let provider = &models["providers"][&pi_provider().name];
    assert_eq!(provider["api"], json!(pi_provider().api));
    let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
    assert_eq!(pi_settings["defaultProvider"], json!(pi_provider().name));
    assert_eq!(pi_settings["defaultTools"], json!([]));
    let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
    let browser = launch(&[]).browser.name;
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), [&browser]);

    let hermes = parse_yaml(&plain_hermes(model, None).unwrap());
    assert_eq!(
        hermes["model"]["provider"],
        json!(TEMPLATES.hermes_provider)
    );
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

#[test]
fn model_names_with_punctuation_round_trip() {
    for id in fixture().punctuated_models {
        let settings = Settings::resolve(&Environment::from_pairs([(
            environment::name(EnvTarget::Model),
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

#[test]
fn both_profiles_start_the_browser_server_and_show_only_its_groups_tools() {
    let tools = ToolEndpoint::fixture();
    let settings = Settings::defaults();
    let timing = settings.tools();
    let hook = fixture().hook;
    let on = launch(&[ToolGroup::Files, ToolGroup::Browser]);
    let server = &on.browser;
    let group = native_tools::tools(RuntimeKind::Pi, &[ToolGroup::Browser]);
    assert_eq!(server.tools.len(), group.len());
    let hermes = parse_yaml(&render_hermes(settings.model(), Some(&tools), &on, &timing).unwrap());
    let acp = hermes["platform_toolsets"]["acp"].as_array().unwrap();
    assert_eq!(acp.last().unwrap(), &json!(server.name));
    let entry = &hermes["mcp_servers"][&server.name];
    assert_eq!(entry["command"], json!(server.command));
    assert_eq!(entry["args"], json!(server.args));
    assert_eq!(entry["env"], json!(server.env));
    assert_eq!(entry["tools"], json!({"include": server.tools}));
    assert!(hermes["mcp_servers"][tools.server_name()].is_object());

    let pi = render_pi(settings.model(), Some(&tools), &on, &hook, None).unwrap();
    let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
    let entry = &mcp["mcpServers"][&server.name];
    assert_eq!(entry["command"], json!(server.command));
    assert_eq!(entry["args"], json!(server.args));
    assert_eq!(entry["env"], json!(server.env));
    assert_eq!(entry["exposure"], json!("hidden"));
    let direct = (server.tools.iter()).map(|tool| (tool.clone(), json!("direct")));
    assert_eq!(entry["toolExposure"], direct.collect::<Value>());
    assert!(mcp["mcpServers"][tools.server_name()].is_object());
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
        // Pi has the owner's HOME, whose skills it would load.
        assert_eq!(pi_settings["skills"], json!(["!skills/**"]));
        let hermes =
            parse_yaml(&render_hermes(settings.model(), Some(&tools), launch, &timing).unwrap());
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
    let hermes = parse_yaml(&render_hermes(settings.model(), Some(&tools), &on, &timing).unwrap());
    assert_eq!(
        hermes["platform_toolsets"]["acp"],
        f.native_tools.hermes_acp
    );
}

#[test]
fn both_runtimes_accept_the_packaged_settings() {
    for os in Os::ALL {
        let settings = Settings::defaults_for(os);
        check_pi_settings(settings.model()).unwrap();
        check_hermes_settings(settings.model(), &settings.tools()).unwrap();
    }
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
    beyond.check_wait = std::time::Duration::from_secs(native_tools::hermes_max_hook_timeout_s());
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
fn identities_follow_the_model_and_provider() {
    let defaults = Settings::defaults_for(Os::Macos);
    let [pi, hermes] =
        [RuntimeKind::Pi, RuntimeKind::Hermes].map(|kind| identity(kind, defaults.model()));
    assert_eq!(pi.model, hermes.model);
    assert_ne!(pi.provider, hermes.provider);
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
