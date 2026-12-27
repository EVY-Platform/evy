use super::*;
use crate::config::{Environment, Settings};
use crate::runtime::browser::{BrowserTools, Off};
use crate::runtime::profile_files::{Launches, Managed, Owns, apply};
use evy_contracts::notes::NOTES;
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
    hermes_env: String,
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
    hook: PathBuf,
    /// Where, on a Mac, the tools of the Notes app.
    notes: PathBuf,
    /// Where they load the extensions EVY installs from, the last only to chat with Claude.
    installed: Vec<PathBuf>,
    native_tools: NativeCase,
    overridden: Overridden,
    punctuated_models: Vec<String>,
    tool_server: ToolCase,
    other_model: String,
    reasoning_effort: String,
    /// Settings that change what a runtime plans for, and with it its identity.
    other_contexts: Vec<std::collections::BTreeMap<String, String>>,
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

fn chats_with_claude() -> Settings {
    let name = environment::name(EnvTarget::ChatModel);
    settings(&std::collections::BTreeMap::from([(
        name.to_owned(),
        "claude".to_owned(),
    )]))
}

fn parse_yaml(text: &str) -> Value {
    serde_saphyr::from_str(text).unwrap()
}

fn launch(groups: &[ToolGroup]) -> LaunchGroups {
    LaunchGroups {
        groups: groups.to_vec(),
        browser: BrowserTools::On {
            server: crate::runtime::browser::fixture_server(Path::new("installs")),
            installed: true,
        },
        google: false,
        os: Os::Macos,
    }
}

/// The name of the browser server in both.
fn browser_name() -> String {
    launch(&[]).browser.server().unwrap().name.clone()
}

fn plain_pi(model: &ModelSettings, tools: Option<&ToolEndpoint>) -> Result<PiProfile> {
    render_pi(
        model,
        tools,
        &launch(&[ToolGroup::Browser]),
        &[fixture().hook],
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
fn both_profiles_name_their_provider_and_only_the_browser_as_a_server() {
    let settings = Settings::defaults();
    let model = settings.model();
    let pi = plain_pi(model, None).unwrap();
    let models: Value = serde_json::from_str(&pi.models_json).unwrap();
    let provider = &models["providers"][&TEMPLATES.pi_provider];
    let template = &TEMPLATES.pi_models["providers"][&TEMPLATES.pi_provider];
    assert_eq!(provider["api"], template["api"]);
    let pi_settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
    assert_eq!(pi_settings["defaultProvider"], json!(TEMPLATES.pi_provider));
    assert_eq!(pi_settings["defaultTools"], json!([]));
    let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
    let browser = browser_name();
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(
        servers.keys().collect::<Vec<_>>(),
        [&pi_server_name(&browser)]
    );

    let hermes = parse_yaml(&plain_hermes(model, None).unwrap());
    assert_eq!(
        hermes["model"]["provider"],
        json!(TEMPLATES.hermes_provider)
    );
    assert_eq!(
        hermes["platform_toolsets"]["acp"],
        json!([NOTES.hermes_toolset, browser])
    );
    let servers = hermes["mcp_servers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), [&browser]);
}

#[test]
fn overrides_reach_both_profiles() {
    let want = fixture().overridden;
    let settings = settings(&want.env);
    let pi = plain_pi(settings.model(), None).unwrap();
    let models: Value = serde_json::from_str(&pi.models_json).unwrap();
    let provider = &models["providers"][&TEMPLATES.pi_provider];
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
        let id = format!("evy-{id}");
        let pi = plain_pi(settings.model(), None).unwrap();
        let models: Value = serde_json::from_str(&pi.models_json).unwrap();
        let entry = &models["providers"][&TEMPLATES.pi_provider]["models"][0];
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
    let browser = browser_name();
    let others = |servers: &mut Value, browser: &str| {
        let taken = servers.as_object_mut().unwrap().remove(browser);
        assert!(taken.is_some(), "the browser server is beside it");
    };
    others(&mut mcp["mcpServers"], &pi_server_name(&browser));
    assert_eq!(mcp["mcpServers"], f.pi["mcpServers"]);
    let mut hermes = parse_yaml(&plain_hermes(settings.model(), Some(&tools)).unwrap());
    assert_eq!(hermes["platform_toolsets"]["acp"], f.hermes_acp);
    others(&mut hermes["mcp_servers"], &browser);
    assert_eq!(hermes["mcp_servers"], f.hermes_mcp_servers);
    assert_eq!(hermes_env(Some(&tools)), f.hermes_env);
    assert_eq!(hermes_env(None), "");
}

/// The agents reach Google's servers only through EVY, with the token of the launch, and see the tools
/// EVY chose. Hermes must wait for Google's question for as long as EVY takes to answer one.
#[test]
fn both_profiles_have_googles_servers_only_while_an_account_is_connected() {
    let tools = ToolEndpoint::fixture();
    let settings = Settings::defaults();
    let timing = settings.tools();
    let shown = |google: bool| {
        let launch = LaunchGroups {
            google,
            ..launch(&[])
        };
        let pi = render_pi(settings.model(), Some(&tools), &launch, &[], None).unwrap();
        let pi: Value = serde_json::from_str(&pi.mcp_json).unwrap();
        let hermes = render_hermes(settings.model(), Some(&tools), &launch, &timing).unwrap();
        (pi["mcpServers"].clone(), parse_yaml(&hermes))
    };
    let (pi, hermes) = shown(true);
    let toolsets = hermes["platform_toolsets"]["acp"].as_array().unwrap();
    let mail = [
        "search_threads",
        "get_thread",
        "create_draft",
        "send_message",
        "trash_thread",
        "update_message_labels",
    ];
    let calendar = [
        "list_events",
        "create_event",
        "update_event",
        "delete_event",
        "respond_to_event",
    ];
    for (name, seen) in [("google-mail", &mail[..]), ("google-calendar", &calendar)] {
        let entry = &pi[pi_server_name(name)];
        assert_eq!(entry["url"], json!(format!("{}/{name}", tools.url())));
        let headers = json!({"Authorization": tools.authorization()});
        assert_eq!(entry["headers"], headers);
        assert_eq!(entry["protocolVersion"], "2026-07-28");
        assert_eq!(entry["includeTools"], json!(seen));
        assert_eq!(entry["directTools"], true);
        assert!(toolsets.contains(&json!(name)), "{toolsets:?}");
        let entry = &hermes["mcp_servers"][name];
        assert_eq!(entry["url"], json!(format!("${{EVY_TOOLS_URL}}/{name}")));
        let headers = json!({"Authorization": "${EVY_TOOLS_AUTH}"});
        assert_eq!(entry["headers"], headers);
        assert_eq!(entry["protocol"], "2026-07-28");
        assert_eq!(
            entry["tools"],
            json!({"include": seen, "resources": false, "prompts": false})
        );
        assert_eq!(entry["elicitation"]["enabled"], true);
        let wait = entry["elicitation"]["timeout"].as_u64().unwrap();
        assert!(std::time::Duration::from_secs(wait) >= timing.check_wait + timing.reply_margin);
    }
    let (pi, hermes) = shown(false);
    for written in [pi, hermes] {
        assert!(!written.to_string().contains("google"), "{written}");
    }
}

/// The adapter names a tool `mcp__<server>_<tool>`, with the server's name as the profile has it.
#[test]
fn pis_adapter_names_a_tool_as_every_runtime_does() {
    use evy_contracts::runtime_names::mcp_tool_name;
    let browser = browser_name();
    let evys = ToolEndpoint::fixture().server_name().to_owned();
    for (server, tool) in [(browser, "list_pages"), (evys, "schedule_create")] {
        let named = format!("mcp__{}_{tool}", pi_server_name(&server));
        assert_eq!(named, mcp_tool_name(&server, tool));
    }
}

/// Those of mine too, as I set them.
#[test]
fn the_direct_tools_are_those_the_settings_show_the_model() {
    let mcp = json!({"mcpServers": {
        "all": {"directTools": true},
        "off": {"directTools": true, "disabled": true},
        "two": {"directTools": ["a", "b"]},
        "none": {"directTools": false},
        "silent": {},
    }});
    assert_eq!(direct_tools(&mcp), "all,two/a,two/b");
    assert_eq!(direct_tools(&json!({})), "");
}

/// The rules take out of an old `.env` exactly the lines a launch writes.
#[test]
fn the_rules_own_the_lines_of_hermes_environment() {
    let rules = &PROFILE_RULES.hermes.env;
    let last = hermes_env(Some(&ToolEndpoint::rotated_fixture()));
    let evys = hermes_env(Some(&ToolEndpoint::fixture()));
    assert_eq!(apply(Some(&json!(last)), &json!(evys), rules), evys);
    assert_eq!(apply(Some(&json!(last)), &json!(""), rules), "");
}

#[test]
fn both_profiles_start_the_browser_server_and_show_only_its_groups_tools() {
    let tools = ToolEndpoint::fixture();
    let settings = Settings::defaults();
    let timing = settings.tools();
    let hook = fixture().hook;
    let on = launch(&[ToolGroup::Files, ToolGroup::Browser]);
    let server = on.browser.server().unwrap();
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

    let pi = render_pi(
        settings.model(),
        Some(&tools),
        &on,
        std::slice::from_ref(&hook),
        None,
    )
    .unwrap();
    let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
    let browser = pi_server_name(&server.name);
    let entry = &mcp["mcpServers"][&browser];
    assert_eq!(entry["command"], json!(server.command));
    assert_eq!(entry["args"], json!(server.args));
    assert_eq!(entry["env"], json!(server.env));
    assert_eq!(entry["includeTools"], json!(server.tools));
    let evys = pi_server_name(tools.server_name());
    assert_eq!(direct_tools(&mcp), format!("{evys},{browser}"));

    let off = LaunchGroups {
        browser: BrowserTools::Off(Off {
            reason: String::new(),
            details: String::new(),
        }),
        ..on
    };
    let pi = render_pi(
        settings.model(),
        Some(&tools),
        &off,
        std::slice::from_ref(&hook),
        None,
    )
    .unwrap();
    let mcp: Value = serde_json::from_str(&pi.mcp_json).unwrap();
    let hermes = parse_yaml(&render_hermes(settings.model(), Some(&tools), &off, &timing).unwrap());
    for (servers, name) in [
        (&mcp["mcpServers"], evys.as_str()),
        (&hermes["mcp_servers"], tools.server_name()),
    ] {
        let names: Vec<_> = servers.as_object().unwrap().keys().collect();
        assert_eq!(names, [name]);
    }
    let acp = hermes["platform_toolsets"]["acp"].as_array().unwrap();
    assert!(!acp.contains(&json!(browser_name())), "{acp:?}");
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
        let pi = render_pi(
            settings.model(),
            Some(&tools),
            launch,
            std::slice::from_ref(&f.hook),
            None,
        )
        .unwrap();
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
    let pi = render_pi(
        settings.model(),
        Some(&tools),
        &on,
        std::slice::from_ref(&f.hook),
        None,
    )
    .unwrap();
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
    let approvals = &TEMPLATES.hermes["approvals"]["timeout"];
    let timeouts = |tools: &ToolSettings| check_hermes_timeouts("config.yaml", approvals, tools);
    let tools = Settings::defaults().tools();
    timeouts(&tools).unwrap();
    assert!(
        std::time::Duration::from_secs(hermes_hook_timeout(&tools))
            >= tools.body_wait + tools.check_wait + tools.reply_margin
    );
    let mut slower = tools;
    slower.body_wait += tools.body_wait;
    assert!(hermes_hook_timeout(&slower) > hermes_hook_timeout(&tools));
    let seconds = approvals.as_u64().unwrap();
    let mut longer = tools;
    longer.check_wait = std::time::Duration::from_secs(seconds);
    assert!(timeouts(&longer).is_err());
    // A wait that, with the reply margin, is a hook timeout Hermes would refuse.
    let mut beyond = tools;
    beyond.check_wait = std::time::Duration::from_secs(native_tools::hermes_max_hook_timeout_s());
    let error = timeouts(&beyond).unwrap_err();
    assert!(format!("{error:#}").contains("maximum"), "{error:#}");
}

#[test]
fn a_hermes_profile_that_answers_for_me_too_early_is_refused() {
    let tools = Settings::defaults().tools();
    let path = Path::new("/profile/config.yaml");
    let check = |timeout: Value| {
        let model = json!({"provider": "custom", "default": "x:1b"});
        let config = json!({"model": model, "approvals": {"timeout": timeout}});
        check_hermes_profile(path, &config, &tools)
    };
    let wait = tools.check_wait.as_secs();
    check(json!(wait + 1)).unwrap();
    for timeout in [json!(wait), json!("300"), json!(null), json!(-1)] {
        let error = check(timeout.clone()).unwrap_err().to_string();
        let start = format!("/profile/config.yaml: approvals.timeout ({timeout} s)");
        assert!(error.starts_with(&start), "{error}");
    }
}

#[test]
fn a_pi_profile_whose_model_is_missing_or_too_small_is_refused() {
    let pi = plain_pi(Settings::defaults().model(), None).unwrap();
    let models: Value = serde_json::from_str(&pi.models_json).unwrap();
    let settings: Value = serde_json::from_str(&pi.settings_json).unwrap();
    let paths = ["/agent/models.json", "/agent/settings.json"].map(Path::new);
    let check = |models: &Value, settings: &Value| {
        check_pi_profile(false, (paths[0], models), (paths[1], settings))
            .map_err(|e| format!("{e:#}"))
    };
    check(&models, &settings).unwrap();

    let other = |key: &str, value: Value| {
        let mut settings = settings.clone();
        settings[key] = value;
        check(&models, &settings).unwrap_err()
    };
    let (provider, id) = (&settings["defaultProvider"], &settings["defaultModel"]);
    let [provider, id] = [provider, id].map(|name| name.as_str().unwrap());
    let says = |selected: String| {
        format!("Pi's settings.json selects {selected}, which models.json does not define.")
    };
    assert_eq!(
        other("defaultModel", json!("x:1b")),
        says(format!("{provider}/x:1b"))
    );
    assert_eq!(
        other("defaultProvider", json!("mine")),
        says(format!("mine/{id}"))
    );
    assert_eq!(
        other("defaultModel", json!(null)),
        says(format!("{provider}/null"))
    );

    let entry = format!("/providers/{provider}/models/0");
    let with = |key: &str, value: Value| {
        let mut models = models.clone();
        models.pointer_mut(&entry).unwrap()[key] = value;
        check(&models, &settings).unwrap_err()
    };
    let small = with("contextWindow", json!(pi_budget().keep_recent));
    assert!(
        small.starts_with("/agent/models.json and /agent/settings.json: "),
        "{small}"
    );
    assert!(small.contains("leave no room"), "{small}");
    let output = with(
        "maxTokens",
        models.pointer(&entry).unwrap()["contextWindow"].clone(),
    );
    assert!(output.contains("does not fit"), "{output}");
    let text = with("contextWindow", json!("65536"));
    assert_eq!(
        text,
        "/agent/models.json: contextWindow must be a token count"
    );
    let compaction = other("compaction", json!({"reserveTokens": 1}));
    assert_eq!(
        compaction,
        "/agent/settings.json: keepRecentTokens must be a token count"
    );
}

/// What a profile EVY rendered names is what EVY's settings say, so that a difference is an edit.
#[test]
fn a_new_profile_names_the_model_of_the_settings() {
    for settings in [
        Settings::defaults_for(Os::Macos),
        other_model(),
        settings(&fixture().overridden.env),
    ] {
        let model = settings.model();
        let path = Path::new("file");
        let (models, own) = (pi_models(model), pi_settings(model));
        let pi = check_pi_profile(false, (path, &models), (path, &own)).unwrap();
        assert_eq!(pi.binding, binding(RuntimeKind::Pi, model));
        let provider = &models["providers"][&TEMPLATES.pi_provider];
        assert_eq!(json!(pi.api), provider["api"]);
        let config = hermes_config(model);
        let hermes = check_hermes_profile(path, &config, &settings.tools()).unwrap();
        assert_eq!(hermes, binding(RuntimeKind::Hermes, model));
    }
}

/// A session is kept only for the same model, at the same address, with the same context.
#[test]
fn a_change_of_any_part_of_the_binding_changes_the_identity() {
    let defaults = Settings::defaults_for(Os::Macos);
    let pi = binding(RuntimeKind::Pi, defaults.model());
    let digest = identity_digest(RuntimeKind::Pi, &pi);
    assert_ne!(digest, identity_digest(RuntimeKind::Hermes, &pi));
    let mut other = [(); 4].map(|()| pi.clone());
    other[0].provider.push('x');
    other[1].model.push('x');
    other[2].address = None;
    other[3].context = None;
    for other in other {
        assert_ne!(
            identity_digest(RuntimeKind::Pi, &other),
            digest,
            "{other:?}"
        );
    }
    for (env, kind) in (fixture().other_contexts.iter()).zip(RuntimeKind::ALL) {
        let changed = settings(env);
        let [changed, before] = [&changed, &defaults].map(|s| binding(kind, s.model()));
        assert_ne!(
            identity_digest(kind, &changed),
            identity_digest(kind, &before),
            "{kind} {env:?}"
        );
    }
}

/// Hermes may leave the address and the context to its own defaults, but not which model it runs.
#[test]
fn a_hermes_profile_that_names_no_model_is_refused() {
    let tools = Settings::defaults().tools();
    let path = Path::new("/profile/config.yaml");
    let check = |model: Value| {
        let config = json!({"model": model, "approvals": {"timeout": 300}});
        check_hermes_profile(path, &config, &tools).map_err(|e| e.to_string())
    };
    let named = check(json!({"provider": "custom", "default": "x:1b"})).unwrap();
    assert_eq!((named.address, named.context), (None, None));
    for (model, key) in [
        (json!({"provider": "custom", "default": null}), "default"),
        (json!({"provider": 1, "default": "x:1b"}), "provider"),
        (json!("x:1b"), "provider"),
    ] {
        let why = format!("/profile/config.yaml: model.{key} must be a name");
        assert_eq!(check(model).unwrap_err(), why);
    }
}

#[test]
fn both_profiles_request_the_shared_reasoning_effort() {
    let f = fixture();
    for settings in [Settings::defaults(), other_model()] {
        assert_eq!(settings.model().reasoning_effort(), f.reasoning_effort);
        let pi = plain_pi(settings.model(), None).unwrap();
        let models: Value = serde_json::from_str(&pi.models_json).unwrap();
        let entry = &models["providers"][&TEMPLATES.pi_provider]["models"][0];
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

/// Each profile file with its rules, as EVY's copy of a launch has it.
fn rendered(
    tools: Option<&ToolEndpoint>,
    groups: &[ToolGroup],
    prefix: Option<&str>,
) -> [(&'static FileRules, Value); 5] {
    let settings = Settings::defaults();
    let claude = chats_with_claude();
    let launch = LaunchGroups {
        google: true,
        ..launch(groups)
    };
    let mut extensions = fixture().installed;
    extensions.extend([fixture().hook, fixture().notes]);
    let pi = render_pi(claude.model(), tools, &launch, &extensions, prefix).unwrap();
    let hermes = |settings: &Settings| {
        let config = render_hermes(settings.model(), tools, &launch, &settings.tools());
        parse_yaml(&config.unwrap())
    };
    let mut fullest = hermes(&settings);
    // Only a Hermes that chats with Claude has it, and that one names no address.
    fullest["auth"] = hermes(&claude)["auth"].clone();
    let json = |text: &str| serde_json::from_str(text).unwrap();
    let rules = &*PROFILE_RULES;
    [
        (&rules.pi.models, json(&pi.models_json)),
        (&rules.pi.settings, json(&pi.settings_json)),
        (&rules.pi.mcp, json(&pi.mcp_json)),
        (&rules.pi.claude_bridge, json(PI_CLAUDE_BRIDGE_JSON)),
        (&rules.hermes.config, fullest),
    ]
}

const EVERY_GROUP: [ToolGroup; 3] = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];

/// The rules name every entry EVY can own, and no other: with every part of a launch there, EVY's
/// lists and servers are exactly theirs.
#[test]
fn every_rule_path_is_one_a_render_can_produce() {
    let tools = ToolEndpoint::fixture();
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    for (rules, evys) in rendered(Some(&tools), &EVERY_GROUP, Some("prefix")) {
        for path in &rules.required {
            assert!(path.get(&evys).is_some(), "{path:?}");
        }
        for Managed { path, owns, .. } in rules.managed.iter().chain(&rules.model) {
            let value = path.get(&evys).unwrap_or_else(|| panic!("{path:?}"));
            let (owned, there) = match owns {
                Owns::Whole => continue,
                Owns::Fields { by, fields } => {
                    for field in fields.iter().chain([by]) {
                        assert!(value[0].get(field).is_some(), "{path:?} {field}");
                    }
                    continue;
                }
                Owns::Entries(owned) => {
                    let list = value.as_array().unwrap().iter();
                    let list = list.map(|entry| entry.as_str().unwrap().to_owned());
                    (owned, list.collect::<Vec<_>>())
                }
                Owns::Names(owned) => {
                    let names = value.as_object().unwrap().keys();
                    (owned, names.cloned().collect())
                }
            };
            // The folder of an extension is this computer's.
            let owned: Vec<String> = (owned.iter())
                .map(|entry| match entry.strip_prefix('*') {
                    Some(end) => there.iter().find(|name| name.ends_with(end)),
                    None => Some(entry),
                })
                .map(|entry| entry.unwrap().clone())
                .collect();
            assert_eq!(sorted(there), sorted(owned), "{path:?}");
        }
    }
}

/// `prepare` has no command prefix, and a host without the tool server no endpoint.
#[test]
fn the_rules_say_which_values_every_launch_has() {
    for (rules, evys) in rendered(None, &[ToolGroup::Browser], None) {
        for managed in rules.managed.iter().filter(|m| m.launches == Launches::All) {
            assert!(managed.path.get(&evys).is_some(), "{:?}", managed.path);
        }
    }
}

/// Whatever the owner did to the values the hook relies on, the next launch has EVY's.
#[test]
fn the_managed_paths_cover_what_the_hook_relies_on() {
    let tools = ToolEndpoint::fixture();
    let hermes = native_tools::hermes();
    let relied_on = [
        &[][..],
        &["/extensions", "/defaultTools", "/shellCommandPrefix"],
        &["/settings", "/mcpServers"],
        &[
            "/provider/userSettings",
            "/provider/disableAllHooks",
            "/provider/systemPromptPreset",
        ],
        &[
            "/approvals/mode",
            "/command_allowlist",
            "/plugins/enabled",
            "/plugins/hook_callback_timeout",
            "/platform_toolsets/acp",
            "/mcp_servers",
        ],
    ];
    assert!(relied_on[4].contains(&format!("/{}", hermes.allowlist_key).as_str()));
    let copies = rendered(Some(&tools), &EVERY_GROUP, Some("prefix"));
    for ((rules, evys), relied_on) in copies.iter().zip(relied_on) {
        for at in relied_on {
            for broken in [json!("mine"), json!(null)] {
                let mut mine = evys.clone();
                *mine.pointer_mut(at).unwrap() = broken;
                assert_eq!(&apply(Some(&mine), evys, rules), evys, "{at}");
            }
        }
        assert_eq!(rules.managed.len(), relied_on.len());
    }
}
