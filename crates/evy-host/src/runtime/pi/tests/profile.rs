//! What a launch does to the profile that is there.

use std::os::unix::fs::PermissionsExt as _;

use evy_test_support::timing::TIMING;
use evy_test_support::waits;

use super::*;

const ALL: [ToolGroup; 3] = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];

fn launch(a: &PiAdapter) -> Result<ModelBinding> {
    a.write_config(&a.launch_now(), None, Some("prefix"))
}

/// [`launch`], with EVY's tools at `tools`.
fn launch_with(a: &PiAdapter, tools: &ToolEndpoint) -> Result<ModelBinding> {
    a.write_config(&a.launch_now(), Some(tools), Some("prefix"))
}

fn path(a: &PiAdapter, file: &str) -> PathBuf {
    a.agent_dir().join(file)
}

fn read(a: &PiAdapter, file: &str) -> String {
    std::fs::read_to_string(path(a, file)).unwrap()
}

fn tree(a: &PiAdapter, file: &str) -> Value {
    serde_json::from_str(&read(a, file)).unwrap()
}

fn edit(a: &PiAdapter, file: &str, change: impl FnOnce(&mut Value)) {
    let mut mine = tree(a, file);
    change(&mut mine);
    std::fs::write(path(a, file), mine.to_string()).unwrap();
}

fn push(list: &mut Value, entry: &str) {
    push_value(list, json!(entry));
}

fn push_value(list: &mut Value, entry: Value) {
    list.as_array_mut().unwrap().push(entry);
}

fn rendered(a: &PiAdapter, tools: Option<&ToolEndpoint>) -> profiles::PiProfile {
    let launch = a.launch_now();
    let mut extensions = vec![
        a.mcp_adapter().path(),
        native_tools::write_pi_hook(&a.layout).unwrap(),
    ];
    extensions.extend(native_tools::write_pi_notes(&a.layout, launch.os).unwrap());
    profiles::render_pi(&a.model(), tools, &launch, &extensions, Some("prefix")).unwrap()
}

#[test]
fn writes_the_tool_server_into_an_owner_only_mcp_config() {
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter_in(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    let mcp = &FX.layout.mcp;
    assert_eq!(read(&a, mcp), rendered(&a, Some(&endpoint)).mcp_json);
    // The next host has another token, and the file only that one.
    let rotated = ToolEndpoint::rotated_fixture();
    let a = adapter_in(tmp.path());
    launch_with(&a, &rotated).unwrap();
    let written = read(&a, mcp);
    assert!(!written.contains(&endpoint.authorization()));
    assert!(written.contains(&rotated.authorization()));
    let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
    let mode = path(&a, mcp).metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, private);
}

/// The launch's own entry, and one of mine, stay when the account comes and goes.
#[test]
fn googles_servers_enter_and_leave_the_profile_with_the_account() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let mcp = &FX.layout.mcp;
    a.write_google(true).unwrap();
    assert!(!path(&a, mcp).exists(), "the next launch writes it");
    a.write_google(false).unwrap();
    launch_with(&a, &ToolEndpoint::fixture()).unwrap();
    edit(&a, mcp, |mine| {
        mine["mcpServers"]["mine"] = json!({"url": FX.mine.address});
    });
    let before = tree(&a, mcp);

    a.write_google(true).unwrap();
    let with = tree(&a, mcp);
    let servers = with["mcpServers"].as_object().unwrap();
    let google = profiles::google::pi_servers(&ToolEndpoint::unissued());
    assert_eq!(
        servers.len(),
        before["mcpServers"].as_object().unwrap().len() + google.len()
    );
    for (name, entry) in &google {
        assert_eq!(&servers[name], entry);
    }
    // The next launch fills in where they are.
    launch_with(&a, &ToolEndpoint::rotated_fixture()).unwrap();
    let filled = tree(&a, mcp)["mcpServers"]["google_mail_"].clone();
    let rotated = ToolEndpoint::rotated_fixture();
    assert_eq!(
        filled["headers"]["Authorization"],
        json!(rotated.authorization())
    );

    launch_with(&a, &ToolEndpoint::fixture()).unwrap();
    a.write_google(false).unwrap();
    assert_eq!(tree(&a, mcp), before);
    launch_with(&a, &ToolEndpoint::fixture()).unwrap();
    assert_eq!(tree(&a, mcp), before);
}

#[test]
fn writes_config_and_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.layout;
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    assert_eq!(a.agent_dir(), tmp.path().join(&l.agent));
    assert!(path(&a, &l.sessions).is_dir());
    assert!(tmp.path().join(&l.workspace).is_dir());
    let evys = rendered(&a, None);
    assert_eq!(read(&a, &l.system), evys.system_md);
    assert_eq!(read(&a, &l.settings), evys.settings_json);
    assert_eq!(read(&a, &l.models), evys.models_json);

    // My own words, and a setting EVY does not know.
    std::fs::write(path(&a, &l.system), "mine").unwrap();
    edit(&a, &l.settings, |mine| {
        mine["theme"] = json!("dark");
        mine["quietStartup"] = json!(false);
        mine.as_object_mut().unwrap().shift_remove("retry");
    });
    let mine = tree(&a, &l.settings);
    launch(&a).unwrap();
    assert_eq!(read(&a, &l.system), "mine");
    assert_eq!(tree(&a, &l.settings), mine);
    assert_eq!(read(&a, &l.models), evys.models_json);
}

/// The launch says which model runs, and an imported chat names it.
#[tokio::test]
async fn my_model_edit_survives_a_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let provider = profiles::binding(RuntimeKind::Pi, &a.model()).provider;
    edit(&a, &FX.layout.models, |mine| {
        let provider = &mut mine["providers"][&provider];
        provider["baseUrl"] = json!(FX.mine.address);
        let mut entry = provider["models"][0].clone();
        entry["id"] = json!(FX.mine.model);
        entry["contextWindow"] = json!(40_000);
        provider["models"].as_array_mut().unwrap().push(entry);
    });
    edit(&a, &FX.layout.settings, |mine| {
        mine["defaultModel"] = json!(FX.mine.model);
    });
    let mine = [&FX.layout.models, &FX.layout.settings].map(|file| read(&a, file));
    let binding = launch(&a).unwrap();
    let left = [&FX.layout.models, &FX.layout.settings].map(|file| read(&a, file));
    assert_eq!(left, mine);
    let named = ModelBinding {
        provider,
        model: FX.mine.model.clone(),
        address: Some(FX.mine.address.clone()),
        context: Some(40_000),
    };
    assert_eq!(binding, named);
    let session = &FX.import.session_id;
    a.import_history(session, &[]).await.unwrap();
    let text = std::fs::read_to_string(a.import_path(session)).unwrap();
    let change: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(change["modelId"], FX.mine.model.as_str());
}

/// EVY's settings with the model of the fixture.
fn changed() -> crate::config::Settings {
    let o = &FX.model_override;
    let env = [(o.variable.as_str(), o.model.as_str())];
    crate::config::Settings::resolve(&crate::config::Environment::from_pairs(env)).unwrap()
}

#[test]
fn a_model_change_in_evy_writes_only_the_model_values() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let l = &FX.layout;
    let changed = changed();
    let new = changed.model();
    a.write_model(new).map(drop).unwrap();
    assert!(!path(&a, &l.models).exists(), "the next launch writes it");

    launch(&a).unwrap();
    let provider = profiles::binding(RuntimeKind::Pi, &a.model()).provider;
    edit(&a, &l.models, |mine| {
        let provider = &mut mine["providers"][&provider];
        provider["baseUrl"] = json!(FX.mine.address);
        provider["headers"] = json!({"mine": "1"});
        provider["models"][0]["id"] = json!(FX.mine.model);
        provider["models"][0]["maxTokens"] = json!(1024);
    });
    edit(&a, &l.settings, |mine| {
        mine["defaultModel"] = json!(FX.mine.model);
        mine["defaultTools"] = json!(["mine"]);
        mine["theme"] = json!("dark");
    });
    let [mut models, mut settings] = [&l.models, &l.settings].map(|file| tree(&a, file));
    a.write_model(new).map(drop).unwrap();
    let evys = profiles::pi_models(new)["providers"][&provider].clone();
    let expected = &mut models["providers"][&provider];
    expected["baseUrl"] = evys["baseUrl"].clone();
    push_value(&mut expected["models"], evys["models"][0].clone());
    settings["defaultModel"] = json!(new.id());
    assert_eq!(tree(&a, &l.models), models);
    assert_eq!(tree(&a, &l.settings), settings);

    // From here the values are mine again; what I add to EVY's entry stays at the next change.
    edit(&a, &l.models, |mine| {
        let entry = &mut mine["providers"][&provider]["models"][1];
        entry["contextWindow"] = json!(30_000);
        entry["maxTokens"] = json!(1000);
    });
    assert_eq!(launch(&a).unwrap().context, Some(30_000));
    a.write_model(new).map(drop).unwrap();
    let entry = tree(&a, &l.models)["providers"][&provider]["models"][1].clone();
    assert_eq!(entry["contextWindow"], json!(new.pi_context()));
    assert_eq!(entry["maxTokens"], json!(1000));
    assert_eq!(launch(&a).unwrap(), profiles::binding(RuntimeKind::Pi, new));
}

/// EVY's settings once it has its copy, and before.
fn copy_and_base() -> [ModelSettings; 2] {
    let settings = crate::config::Settings::defaults();
    let copy = settings.model().clone();
    let base = copy.clone().without_copy();
    assert_ne!(copy.id(), base.id());
    [copy, base]
}

#[test]
fn an_untouched_profile_naming_the_base_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    assert_eq!(a.named_model().unwrap(), None);
    let [copy, base] = copy_and_base();
    a.use_model(&base);
    launch(&a).unwrap();
    let files = || [&FX.layout.models, &FX.layout.settings].map(|file| read(&a, file));
    let before = files();
    a.use_model(&copy);
    let named = profiles::binding(RuntimeKind::Pi, &base);
    assert_eq!(launch(&a).unwrap(), named);
    assert_eq!(a.named_model().unwrap(), Some(named));
    assert_eq!(files(), before);
}

#[test]
fn an_edited_profile_naming_the_base_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let [copy, base] = copy_and_base();
    a.use_model(&base);
    launch(&a).unwrap();
    edit(&a, &FX.layout.settings, |mine| {
        mine["theme"] = json!("dark");
    });
    let provider = profiles::binding(RuntimeKind::Pi, &base).provider;
    edit(&a, &FX.layout.models, |mine| {
        mine["providers"][&provider]["models"][0]["contextWindow"] = json!(40_000);
    });
    let files = || [&FX.layout.models, &FX.layout.settings].map(|file| tree(&a, file));
    let before = files();
    a.use_model(&copy);
    let binding = launch(&a).unwrap();
    assert_eq!(
        (binding.model.as_str(), binding.context),
        (base.id(), Some(40_000))
    );
    assert_eq!(files(), before);
}

#[test]
fn a_model_change_that_is_undone_leaves_my_files_as_they_were() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let [copy, base] = copy_and_base();
    a.use_model(&base);
    launch(&a).unwrap();
    // My own layout of the file, which a write of EVY's does not keep.
    let mine = tree(&a, &FX.layout.settings).to_string();
    std::fs::write(path(&a, &FX.layout.settings), &mine).unwrap();
    let models = read(&a, &FX.layout.models);
    let put_back = a.write_model(&copy).unwrap();
    assert_eq!(a.named_model().unwrap().unwrap().model, copy.id());
    put_back().unwrap();
    assert_eq!(read(&a, &FX.layout.settings), mine);
    assert_eq!(read(&a, &FX.layout.models), models);

    let put_back = a.write_model(&copy).unwrap();
    edit(&a, &FX.layout.settings, |mine| {
        mine["theme"] = json!("dark");
    });
    let edited = read(&a, &FX.layout.settings);
    let refused = put_back().unwrap_err().to_string();
    assert!(refused.contains("was edited since"), "{refused}");
    assert_eq!(read(&a, &FX.layout.settings), edited);
}

#[test]
fn a_model_change_puts_back_the_whole_of_a_provider_i_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    edit(&a, &FX.layout.models, |mine| mine["providers"] = json!({}));
    let changed = changed();
    a.write_model(changed.model()).map(drop).unwrap();
    let evys = profiles::pi_models(changed.model());
    assert_eq!(tree(&a, &FX.layout.models)["providers"], evys["providers"]);
}

#[test]
fn a_model_change_refuses_providers_that_are_no_mapping() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let provider = profiles::binding(RuntimeKind::Pi, &a.model()).provider;
    let files = || [&FX.layout.models, &FX.layout.settings].map(|file| read(&a, file));
    for (providers, at) in [
        (json!("mine"), "providers".to_owned()),
        (json!({&provider: "mine"}), format!("providers.{provider}")),
    ] {
        edit(&a, &FX.layout.models, |mine| mine["providers"] = providers);
        let mine = files();
        let refused = a.write_model(changed().model()).map(drop);
        let error = refused.unwrap_err().to_string();
        let why = format!(
            "Pi's {} cannot be read: the value at {at} is not a mapping. EVY left it unchanged.",
            FX.layout.models
        );
        assert_eq!(error, why);
        assert_eq!(files(), mine);
    }
}

#[test]
fn a_tool_of_a_group_i_turned_off_is_taken_out_of_default_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = &FX.layout.settings;
    launch(&with_groups(tmp.path(), &ALL)).unwrap();
    let a = with_groups(tmp.path(), &[ToolGroup::Files, ToolGroup::Browser]);
    edit(&a, settings, |mine| {
        push(&mut mine["defaultTools"], "mine");
    });
    launch(&a).unwrap();
    let mut tools = native_tools::builtin_tools(RuntimeKind::Pi, &[ToolGroup::Files]);
    tools.push("mine".to_owned());
    assert_eq!(tree(&a, settings)["defaultTools"], json!(tools));
}

#[test]
fn an_extension_i_added_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = &FX.layout.settings;
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let evys = tree(&a, settings)["extensions"].clone();
    // The hook of a data folder that was moved is EVY's too.
    edit(&a, settings, |mine| {
        mine["extensions"] = json!(["/mine/tool.ts", "/moved/hooks/evy-hook.ts"]);
    });
    launch(&a).unwrap();
    let mut expected = vec![json!("/mine/tool.ts")];
    expected.extend(evys.as_array().unwrap().iter().cloned());
    assert_eq!(tree(&a, settings)["extensions"], json!(expected));
}

/// What Pi's profile calls the browser's server.
fn browser_in_pi(a: &PiAdapter) -> String {
    profiles::pi_server_name(&a.launch_now().browser.server().unwrap().name)
}

#[test]
fn a_server_i_added_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let mcp = &FX.layout.mcp;
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let evys = tree(&a, mcp)["mcpServers"].clone();
    let browser = browser_in_pi(&a);
    edit(&a, mcp, |mine| {
        mine["mcpServers"]["mine"] = json!({"command": "mine"});
        mine["mcpServers"][&browser] = json!({"command": "another"});
    });
    launch(&a).unwrap();
    let servers = &tree(&a, mcp)["mcpServers"];
    assert_eq!(servers["mine"], json!({"command": "mine"}));
    assert_eq!(servers[&browser], evys[&browser]);
}

/// The profile of an EVY that used the MCP client that is part of Pi.
#[test]
fn an_older_profile_moves_to_the_adapter_and_my_own_servers_stay_where_they_were() {
    let tmp = tempfile::tempdir().unwrap();
    let (l, a) = (&FX.layout, adapter_in(tmp.path()));
    launch(&a).unwrap();
    assert!(!path(&a, &l.builtin_mcp).exists(), "nothing makes one");
    let old = json!({"mcpServers": {
        "evy-schedule": {"headers": {"Authorization": "Bearer old"}},
        "mine": {"command": "mine"},
        "chrome-devtools": {"command": "old"},
    }});
    std::fs::write(path(&a, &l.builtin_mcp), old.to_string()).unwrap();
    std::fs::remove_file(path(&a, &l.mcp)).unwrap();
    let hook = native_tools::write_pi_hook(&a.layout).unwrap();
    edit(&a, &l.settings, |mine| {
        mine["extensions"] = json!(["-builtin:tool-search", hook]);
    });
    let endpoint = ToolEndpoint::fixture();
    launch_with(&a, &endpoint).unwrap();
    let mine = json!({"mcpServers": {"mine": {"command": "mine"}}});
    assert_eq!(tree(&a, &l.builtin_mcp), mine);
    assert_eq!(read(&a, &l.mcp), rendered(&a, Some(&endpoint)).mcp_json);
    let loaded = tree(&a, &l.settings)["extensions"].clone();
    for entry in [json!("-builtin:mcp"), json!(a.mcp_adapter().path())] {
        assert!(loaded.as_array().unwrap().contains(&entry), "{loaded}");
    }
}

#[test]
fn a_server_evy_does_not_render_this_launch_is_taken_out() {
    let tmp = tempfile::tempdir().unwrap();
    let mcp = &FX.layout.mcp;
    let endpoint = ToolEndpoint::fixture();
    let a = adapter_in(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    let evys = profiles::pi_server_name(endpoint.server_name());
    assert!(tree(&a, mcp)["mcpServers"][evys].is_object());
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let servers = tree(&a, mcp)["mcpServers"].clone();
    let names: Vec<_> = servers.as_object().unwrap().keys().collect();
    assert_eq!(names, [&browser_in_pi(&a)]);
}

#[tokio::test]
async fn a_profile_that_fails_its_check_stops_the_launch_and_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let a = launching_fake(tmp.path(), &FX.launch.bare_program);
    launch(&a).unwrap();
    let l = &FX.layout;
    edit(&a, &l.settings, |mine| {
        mine["defaultModel"] = json!("gone:1b");
        mine["defaultTools"] = json!([]);
    });
    let files = || [&l.models, &l.settings, &l.mcp, &l.system].map(|file| read(&a, file));
    let mine = files();
    let hook = HookEndpoint::fixture();
    let error = a.start(LogSink::discard(), hook.into()).await.unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("gone:1b, which models.json does not define"),
        "{error}"
    );
    assert!(a.group.lock().unwrap().is_none());
    assert_eq!(files(), mine);
}

#[test]
fn a_linked_profile_folder_is_refused_before_anything_is_written_in_it() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    assert_refuses_a_linked_folder(&a.agent_dir(), || launch(&a));
}

#[test]
fn two_launches_do_not_interleave() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    let written = || path(&a, &FX.layout.models).exists();
    std::thread::scope(|threads| {
        let first = a.profile.lock().unwrap();
        let second = threads.spawn(|| launch(&a));
        assert!(!waits::reached_blocking(TIMING.settle(), written));
        drop(first);
        second.join().unwrap().unwrap();
    });
    assert!(written());
}

/// The provider is an extension's, so `models.json` keeps only EVY's own model.
#[test]
fn the_choice_of_claude_is_written_and_taken_back() {
    let tmp = tempfile::tempdir().unwrap();
    let l = &FX.layout;
    let local = adapter_in(tmp.path());
    launch(&local).unwrap();
    let before = [&l.models, &l.settings].map(|file| tree(&local, file));
    let bridge_settings = &CLAUDE.pi.bridge_settings;
    assert!(!path(&local, bridge_settings).exists());

    let claude = PiAdapter::new(&chats_with_claude(tmp.path()));
    drop(claude.write_model(&claude.model()).unwrap());
    let binding = launch(&claude).unwrap();
    assert_eq!(binding, profiles::binding(RuntimeKind::Pi, &claude.model()));
    let settings = tree(&claude, &l.settings);
    assert_eq!(settings["defaultProvider"], "claude-bridge");
    assert_eq!(settings["defaultModel"], "claude-sonnet-5-6");
    let bridge = claude.bridge().unwrap().path();
    let loaded = settings["extensions"].as_array().unwrap();
    assert!(loaded.contains(&json!(bridge)), "{loaded:?}");
    assert_eq!(tree(&claude, &l.models), before[0]);
    let evys: Value = serde_json::from_str(profiles::PI_CLAUDE_BRIDGE_JSON).unwrap();
    assert_eq!(tree(&claude, bridge_settings), evys);

    // Without the choice Pi does not run on Claude, whatever its profile says.
    let error = launch(&local).unwrap_err().to_string();
    let named = "claude-bridge/claude-sonnet-5-6";
    assert!(error.contains(named), "{error}");
    drop(local.write_model(&local.model()).unwrap());
    let evys = profiles::binding(RuntimeKind::Pi, &local.model());
    assert_eq!(launch(&local).unwrap(), evys);
    let after = [&l.models, &l.settings].map(|file| tree(&local, file));
    assert_eq!(after, before);
}

/// An adapter that chats with Claude, with every program in its home and `npm` as its npm.
fn with_npm(root: &Path, npm: &str) -> PiAdapter {
    let a = PiAdapter::for_owner(&chats_with_claude(root), owner());
    let home = a.programs.home();
    fake_home::put_pi(home, &FX.launch.bare_program);
    fake_home::put_browser_server(home);
    fake_home::put(home, &HOME.npm, npm);
    a
}

/// What an npm that installs an extension leaves, and what it notes in `calls` beside its folder.
const INSTALLS: &str = "#!/bin/sh\n\
    echo \"${PWD##*/} $* $npm_config_cache\" >> ../calls\n\
    mkdir -p \"node_modules/pi-${PWD##*/}\" \"$npm_config_cache\"\n";

fn installs_of(a: &PiAdapter) -> Vec<String> {
    let noted = a.layout.runtime_dir(RuntimeKind::Pi).join("calls");
    let noted = std::fs::read_to_string(noted).unwrap();
    noted.lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn each_extension_is_installed_once_and_again_when_it_is_gone_or_another() {
    let tmp = tempfile::tempdir().unwrap();
    let a = with_npm(tmp.path(), INSTALLS);
    let progress = ProgressSink::discard();
    a.prepare(&progress).await.unwrap();
    a.prepare(&progress).await.unwrap();
    let mut installs = installs_of(&a);
    assert_eq!(installs.len(), 2, "{installs:?}");
    for (call, folder) in installs.iter().zip(["mcp-adapter", "claude-bridge"]) {
        assert!(call.starts_with(&format!("{folder} ci ")), "{call}");
        assert!(call.contains("--ignore-scripts"), "{call}");
        let cache = Path::new(call.rsplit(' ').next().unwrap());
        assert!(cache.starts_with(tmp.path()), "{call}");
        assert!(!cache.exists(), "the cache is of no more use");
    }

    let extensions = || [a.mcp_adapter(), a.bridge().unwrap()];
    let gone = |extension: &Extension| std::fs::remove_dir_all(extension.path()).unwrap();
    let ways: [&dyn Fn(&Extension); 2] = [&gone, &Extension::pretend_another_was_installed];
    for (extension, no_longer_installed) in
        ways.iter().flat_map(|way| extensions().map(|e| (e, way)))
    {
        no_longer_installed(&extension);
        let start = a.start(LogSink::discard(), HookEndpoint::fixture().into());
        let error = start.await.expect_err("not what EVY installs");
        assert!(error.is::<ProgramsChanged>(), "{error:#}");
        a.prepare(&progress).await.unwrap();
        assert!(extension.is_installed().unwrap());
        installs.push(String::new());
        assert_eq!(installs_of(&a).len(), installs.len());
    }
}

#[tokio::test]
async fn an_extension_that_was_not_installed_to_the_end_fails_the_prepare() {
    let tmp = tempfile::tempdir().unwrap();
    let halfway = format!("{INSTALLS}echo 'no network' >&2\nexit 1\n");
    let a = with_npm(tmp.path(), INSTALLS);
    let progress = ProgressSink::discard();
    let bridge = a.bridge().unwrap();
    // The first is installed first, so its failure is the one that is told.
    for (extension, named) in [
        (&bridge, "pi-claude-bridge"),
        (&a.mcp_adapter(), "pi-mcp-adapter"),
    ] {
        fake_home::put(a.programs.home(), &HOME.npm, INSTALLS);
        a.prepare(&progress).await.unwrap();
        std::fs::remove_dir_all(extension.path()).unwrap();
        fake_home::put(a.programs.home(), &HOME.npm, &halfway);
        for _ in 0..2 {
            let failed = format!("{:#}", a.prepare(&progress).await.unwrap_err());
            assert!(failed.contains(named), "{failed}");
            assert!(failed.contains("no network"), "{failed}");
            assert!(!extension.is_installed().unwrap());
        }
    }
}

/// Before I choose Claude for a chat on the local model.
#[tokio::test]
async fn what_only_claude_needs_is_installed_before_pi_uses_it() {
    let tmp = tempfile::tempdir().unwrap();
    let claude = with_npm(tmp.path(), "#!/bin/sh\necho 'no network' >&2\nexit 1\n");
    let a = PiAdapter::for_owner(&config_in(tmp.path()), owner());
    let progress = ProgressSink::discard();
    a.ensure_reach(&a.model(), &progress).await.unwrap();
    let failed = a.ensure_reach(&claude.model(), &progress).await;
    let failed = format!("{:#}", failed.unwrap_err());
    assert!(failed.contains("no network"), "{failed}");

    fake_home::put(a.programs.home(), &HOME.npm, INSTALLS);
    a.ensure_reach(&claude.model(), &progress).await.unwrap();
    let installs = installs_of(&a);
    assert_eq!(installs.len(), 1, "{installs:?}");
    assert!(claude.bridge().unwrap().is_installed().unwrap());
    assert!(a.bridge().is_none(), "the chat stays on the local model");
}

/// What leads Claude Code to its login reaches Pi only when it chats with Claude.
#[test]
fn the_place_of_my_claude_login_is_passed_on_only_to_a_pi_that_uses_it() {
    let tmp = tempfile::tempdir().unwrap();
    let programs = fake_home::programs(&fake_home::home_of(tmp.path()));
    let place = ("CLAUDE_CONFIG_DIR".into(), "/its/place".into());
    let owner = HostEnvironment::from_vars(owner().vars().iter().cloned().chain([place]));
    let passed = |config: &HostConfig| {
        let a = PiAdapter::for_owner(config, owner.clone());
        let spec = a.spec(&programs, "/bin", None).unwrap();
        spec.env_value("CLAUDE_CONFIG_DIR").is_some()
    };
    assert!(passed(&chats_with_claude(tmp.path())));
    assert!(!passed(&config_in(tmp.path())));
}

fn chats_with_claude(root: &Path) -> HostConfig {
    let env = [("EVY_CHAT_MODEL", "claude")];
    let env = crate::config::Environment::from_pairs(env);
    config_in(root).with_settings(crate::config::Settings::resolve(&env).unwrap())
}
