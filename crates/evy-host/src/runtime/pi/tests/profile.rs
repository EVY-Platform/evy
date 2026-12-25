//! What a launch does to the profile that is there.

use std::os::unix::fs::PermissionsExt as _;

use evy_test_support::timing::TIMING;
use evy_test_support::waits;

use super::*;

const ALL: [ToolGroup; 3] = [ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser];

fn launch(a: &PiAdapter) -> Result<()> {
    a.write_config(&a.launch_now(), Some("prefix"))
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
    list.as_array_mut().unwrap().push(json!(entry));
}

fn rendered(a: &PiAdapter, tools: Option<&ToolEndpoint>) -> profiles::PiProfile {
    let hook = native_tools::write_pi_hook(&a.layout).unwrap();
    profiles::render_pi(&a.model, tools, &a.launch_now(), &hook, Some("prefix")).unwrap()
}

#[test]
fn writes_the_tool_server_into_an_owner_only_mcp_config() {
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter_in(tmp.path()).with_tools(endpoint.clone());
    launch(&a).unwrap();
    let mcp = &FX.layout.mcp;
    assert_eq!(read(&a, mcp), rendered(&a, Some(&endpoint)).mcp_json);
    // The next host has another token, and the file only that one.
    let rotated = ToolEndpoint::rotated_fixture();
    let a = adapter_in(tmp.path()).with_tools(rotated.clone());
    launch(&a).unwrap();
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

#[test]
fn my_model_edit_survives_a_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let provider = profiles::pi_provider().name;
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
    launch(&a).unwrap();
    let left = [&FX.layout.models, &FX.layout.settings].map(|file| read(&a, file));
    assert_eq!(left, mine);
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
    let browser = a.launch_now().browser.name;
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
    let a = adapter_in(tmp.path()).with_tools(endpoint.clone());
    launch(&a).unwrap();
    assert!(tree(&a, mcp)["mcpServers"][endpoint.server_name()].is_object());
    let a = adapter_in(tmp.path());
    launch(&a).unwrap();
    let servers = tree(&a, mcp)["mcpServers"].clone();
    let names: Vec<_> = servers.as_object().unwrap().keys().collect();
    assert_eq!(names, [&a.launch_now().browser.name]);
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
    let error = a.start(LogSink::discard(), hook).await.unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("gone:1b, which models.json does not define"),
        "{error}"
    );
    assert!(a.group.lock().unwrap().is_none());
    assert_eq!(files(), mine);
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
