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
    let hook = native_tools::write_pi_hook(&a.layout).unwrap();
    profiles::render_pi(&a.model(), tools, &a.launch_now(), &hook, Some("prefix")).unwrap()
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

#[test]
fn a_server_i_added_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let mcp = &FX.layout.mcp;
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let evys = tree(&a, mcp)["mcpServers"].clone();
    let browser = a.launch_now().browser.server().unwrap().name.clone();
    edit(&a, mcp, |mine| {
        mine["mcpServers"]["mine"] = json!({"command": "mine"});
        mine["mcpServers"][&browser] = json!({"command": "another"});
    });
    launch(&a).unwrap();
    let servers = &tree(&a, mcp)["mcpServers"];
    assert_eq!(servers["mine"], json!({"command": "mine"}));
    assert_eq!(servers[&browser], evys[&browser]);
}

#[test]
fn a_server_evy_does_not_render_this_launch_is_taken_out() {
    let tmp = tempfile::tempdir().unwrap();
    let mcp = &FX.layout.mcp;
    let endpoint = ToolEndpoint::fixture();
    let a = adapter_in(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    assert!(tree(&a, mcp)["mcpServers"][endpoint.server_name()].is_object());
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let servers = tree(&a, mcp)["mcpServers"].clone();
    let names: Vec<_> = servers.as_object().unwrap().keys().collect();
    assert_eq!(
        names,
        [&a.launch_now().browser.server().unwrap().name.clone()]
    );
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
