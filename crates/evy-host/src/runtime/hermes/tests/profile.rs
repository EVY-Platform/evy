//! What a launch does to the profile that is there.

use std::os::unix::fs::PermissionsExt as _;

use super::*;

fn launch(a: &HermesAdapter) -> Result<ModelBinding> {
    a.write_files(&a.launch_now(), None)
}

/// [`launch`], with EVY's tools at `tools`.
fn launch_with(a: &HermesAdapter, tools: &ToolEndpoint) -> Result<ModelBinding> {
    a.write_files(&a.launch_now(), Some(tools))
}

fn read(a: &HermesAdapter) -> String {
    std::fs::read_to_string(a.config_path()).unwrap()
}

fn tree(a: &HermesAdapter) -> Value {
    serde_saphyr::from_str(&read(a)).unwrap()
}

fn edit(a: &HermesAdapter, change: impl FnOnce(&mut Value)) {
    let mut mine = tree(a);
    change(&mut mine);
    std::fs::write(a.config_path(), serde_saphyr::to_string(&mine).unwrap()).unwrap();
}

fn push(list: &mut Value, entry: &str) {
    list.as_array_mut().unwrap().push(json!(entry));
}

/// The host starts twice, each time with a tool server of its own.
#[test]
fn a_new_tool_server_changes_only_its_lines_of_the_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    let config = read(&a);
    assert_eq!(config, rendered(&a, Some(&endpoint)));
    assert!(!config.contains(&endpoint.authorization()));
    let env = || std::fs::read_to_string(a.env_path()).unwrap();
    assert_eq!(env(), profiles::hermes_env(Some(&endpoint)));

    let mine = "# mine\nMINE=1\n";
    std::fs::write(a.env_path(), format!("{mine}{}", env())).unwrap();
    let rotated = ToolEndpoint::rotated_fixture();
    let next = adapter(tmp.path());
    launch_with(&next, &rotated).unwrap();
    assert_eq!(read(&next), config);
    let evys = profiles::hermes_env(Some(&rotated));
    assert_eq!(env(), format!("{mine}{evys}"));

    let private = u32::from_str_radix(&FX.private_mode, 8).unwrap();
    for path in [a.config_path(), a.env_path()] {
        let mode = path.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, private, "{}", path.display());
    }
}

/// A profile of an EVY that wrote the address and the token into `config.yaml` itself.
#[test]
fn a_token_in_the_config_gives_way_to_the_reference() {
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    let evys = tree(&a);
    let server = endpoint.server_name();
    edit(&a, |mine| {
        let headers = json!({"Authorization": endpoint.authorization()});
        mine["mcp_servers"][server] = json!({"url": endpoint.url(), "headers": headers});
    });
    launch_with(&a, &endpoint).unwrap();
    assert_eq!(tree(&a), evys);
}

#[test]
fn write_files_creates_folders_and_keeps_my_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    assert!(tmp.path().join(&FX.workspace_dir).is_dir());
    assert!(tmp.path().join(&FX.launch.locks).is_dir());
    assert_eq!(read(&a), rendered(&a, None));
    let mut names: Vec<_> = std::fs::read_dir(a.config_path().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, FX.profile_files);

    edit(&a, |mine| {
        mine["display"] = json!({"skin": "mine"});
        mine["agent"]["reasoning_effort"] = json!("high");
        mine.as_object_mut().unwrap().shift_remove("auxiliary");
    });
    let mine = read(&a);
    launch(&a).unwrap();
    assert_eq!(read(&a), mine);
}

#[test]
fn a_saved_always_allow_is_emptied_at_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    let (list, mode) = ("command_allowlist", "mode");
    edit(&a, |mine| {
        push(&mut mine[list], "rm -rf");
        mine["approvals"][mode] = json!("off");
    });
    launch(&a).unwrap();
    assert_eq!(tree(&a)[list], json!([]));
    assert_eq!(tree(&a)["approvals"][mode], "manual");
}

/// Hermes leaves out what equals a default of its own when it saves the file.
#[test]
fn my_model_edit_survives_a_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    let evys = tree(&a);
    edit(&a, |mine| {
        mine["model"]["default"] = json!(FX.mine.model);
        mine["model"]["base_url"] = json!(FX.mine.address);
        mine["approvals"] = json!({});
    });
    let packaged = crate::config::Settings::defaults();
    let named = ModelBinding {
        model: FX.mine.model.clone(),
        address: Some(FX.mine.address.clone()),
        ..profiles::binding(RuntimeKind::Hermes, packaged.model())
    };
    assert_eq!(launch(&a).unwrap(), named);
    let mine = tree(&a);
    assert_eq!(mine["model"]["default"], FX.mine.model.as_str());
    assert_eq!(mine["model"]["base_url"], FX.mine.address.as_str());
    assert_eq!(
        mine["model"]["context_length"],
        evys["model"]["context_length"]
    );
    assert_eq!(mine["approvals"], evys["approvals"]);
}

#[test]
fn a_model_change_in_evy_writes_only_the_model_values() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    let packaged = crate::config::Settings::defaults();
    let evys = packaged.model();
    a.write_model(evys).map(drop).unwrap();
    assert!(!a.config_path().exists(), "the next launch writes it");

    launch(&a).unwrap();
    edit(&a, |mine| {
        mine["model"] = json!({
            "provider": "mine",
            "default": FX.mine.model,
            "base_url": FX.mine.address,
            "context_length": 70_000,
            "temperature": 1,
        });
        mine["plugins"]["enabled"] = json!([]);
        mine["display"] = json!({"skin": "mine"});
    });
    let mut expected = tree(&a);
    a.write_model(evys).map(drop).unwrap();
    expected["model"] = profiles::hermes_config(evys)["model"].clone();
    expected["model"]["temperature"] = json!(1);
    assert_eq!(tree(&a), expected);
    let binding = profiles::binding(RuntimeKind::Hermes, evys);
    assert_eq!(launch(&a).unwrap(), binding);
}

/// The model, the entry of EVY's own tools, and a server and a toolset of mine stay when the account
/// comes and goes.
#[test]
fn googles_servers_enter_and_leave_the_profile_with_the_account() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    a.write_google(true).unwrap();
    assert!(!a.config_path().exists(), "the next launch writes it");
    a.write_google(false).unwrap();
    launch_with(&a, &ToolEndpoint::fixture()).unwrap();
    edit(&a, |mine| {
        mine["mcp_servers"]["mine"] = json!({"url": FX.mine.address});
        push(&mut mine["platform_toolsets"]["acp"], "mine");
    });
    let before = tree(&a);

    a.write_google(true).unwrap();
    let with = tree(&a);
    let google = profiles::hermes_google(true, &a.timing);
    let names = google["platform_toolsets"]["acp"].as_array().unwrap();
    let mut toolsets = before["platform_toolsets"]["acp"]
        .as_array()
        .unwrap()
        .clone();
    toolsets.extend(names.iter().cloned());
    assert_eq!(with["platform_toolsets"]["acp"], json!(toolsets));
    let mut servers = before["mcp_servers"].as_object().unwrap().clone();
    servers.extend(google["mcp_servers"].as_object().unwrap().clone());
    assert_eq!(with["mcp_servers"], json!(servers));
    // The next launch has them too, and changes nothing.
    launch_with(&a, &ToolEndpoint::rotated_fixture()).unwrap();
    assert_eq!(tree(&a), with);

    a.write_google(false).unwrap();
    assert_eq!(tree(&a), before);
    launch_with(&a, &ToolEndpoint::fixture()).unwrap();
    assert_eq!(tree(&a), before);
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
    let a = adapter(tmp.path());
    assert_eq!(a.named_model().unwrap(), None);
    let [copy, base] = copy_and_base();
    a.use_model(&base);
    launch(&a).unwrap();
    let before = std::fs::read_to_string(a.config_path()).unwrap();
    a.use_model(&copy);
    let named = profiles::binding(RuntimeKind::Hermes, &base);
    assert_eq!(launch(&a).unwrap(), named);
    assert_eq!(a.named_model().unwrap(), Some(named));
    assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), before);

    let put_back = a.write_model(&copy).unwrap();
    assert_eq!(a.named_model().unwrap().unwrap().model, copy.id());
    put_back().unwrap();
    assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), before);
}

#[test]
fn an_edited_profile_naming_the_base_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    let [copy, base] = copy_and_base();
    a.use_model(&base);
    launch(&a).unwrap();
    edit(&a, |mine| {
        mine["model"]["temperature"] = json!(1);
        mine["display"] = json!({"skin": "mine"});
    });
    let before = tree(&a);
    a.use_model(&copy);
    assert_eq!(launch(&a).unwrap().model, base.id());
    assert_eq!(tree(&a), before);
}

#[test]
fn a_plugin_i_added_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    edit(&a, |mine| mine["plugins"]["enabled"] = json!(["mine"]));
    launch(&a).unwrap();
    let enabled = json!(["mine", native_tools::hermes_plugin()]);
    assert_eq!(tree(&a)["plugins"]["enabled"], enabled);
}

#[test]
fn a_server_i_added_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    let evys = tree(&a);
    let browser = a.launch_now().browser.server().unwrap().name.clone();
    edit(&a, |mine| {
        mine["mcp_servers"]["mine"] = json!({"command": "mine"});
        mine["mcp_servers"][&browser]["command"] = json!("another");
        push(&mut mine["platform_toolsets"]["acp"], "mine");
    });
    launch(&a).unwrap();
    let mine = tree(&a);
    let servers = &mine["mcp_servers"];
    assert_eq!(servers["mine"], json!({"command": "mine"}));
    assert_eq!(servers[&browser], evys["mcp_servers"][&browser]);
    let acp = mine["platform_toolsets"]["acp"].as_array().unwrap();
    assert_eq!(acp.last().unwrap(), "mine");
}

#[test]
fn a_server_evy_does_not_render_this_launch_is_taken_out() {
    let tmp = tempfile::tempdir().unwrap();
    let endpoint = ToolEndpoint::fixture();
    let a = adapter(tmp.path());
    launch_with(&a, &endpoint).unwrap();
    assert!(tree(&a)["mcp_servers"][endpoint.server_name()].is_object());
    let a = adapter(tmp.path());
    launch(&a).unwrap();
    let evys: Value = serde_saphyr::from_str(&rendered(&a, None)).unwrap();
    assert_eq!(tree(&a), evys);
}

#[test]
fn a_toolset_of_a_group_turned_off_is_taken_out() {
    let tmp = tempfile::tempdir().unwrap();
    let with = |groups: &[ToolGroup]| {
        let settings = crate::config::Settings::defaults();
        let settings = settings.with_native_tools(RuntimeKind::Hermes, groups);
        hosted(tmp.path(), settings.unwrap())
    };
    let a = with(&[ToolGroup::Files, ToolGroup::Shell, ToolGroup::Browser]);
    launch(&a).unwrap();
    edit(&a, |mine| {
        push(&mut mine["platform_toolsets"]["acp"], "web");
    });
    let a = with(&[ToolGroup::Files, ToolGroup::Browser]);
    launch(&a).unwrap();
    let mut toolsets = native_tools::hermes_toolsets(&[ToolGroup::Files], a.launch_now().os);
    toolsets.extend([
        a.launch_now().browser.server().unwrap().name.clone(),
        "web".to_owned(),
    ]);
    assert_eq!(tree(&a)["platform_toolsets"]["acp"], json!(toolsets));
}

#[tokio::test]
async fn a_profile_that_fails_its_check_stops_the_launch_and_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let a = hosted(tmp.path(), crate::config::Settings::defaults());
    seeded(&a, "exit 1", "");
    launch(&a).unwrap();
    for (mine, why) in [
        ("approvals: {timeout: 1}\n", "approvals.timeout (1 s)"),
        ("approvals: [\n", "config.yaml cannot be read"),
    ] {
        std::fs::write(a.config_path(), mine).unwrap();
        let hook = HookEndpoint::fixture();
        let error = a.start(LogSink::discard(), hook.into()).await.unwrap_err();
        assert!(format!("{error:#}").contains(why), "{error:#}");
        assert!(a.gateway.lock().await.is_none());
        assert_eq!(read(&a), mine);
    }
}

#[test]
fn a_linked_profile_folder_is_refused_before_anything_is_written_in_it() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    let folder = profile_dir(&a.layout.hermes_data());
    assert_refuses_a_linked_folder(&folder, || launch(&a));
}

#[test]
fn two_launches_do_not_interleave() {
    let tmp = tempfile::tempdir().unwrap();
    let a = adapter(tmp.path());
    let written = || a.config_path().exists();
    std::thread::scope(|threads| {
        let first = a.profile.lock().unwrap();
        let second = threads.spawn(|| launch(&a));
        assert!(!waits::reached_blocking(TIMING.settle(), written));
        drop(first);
        second.join().unwrap().unwrap();
    });
    assert!(written());
}

fn chats_with_claude(root: &Path) -> HermesAdapter {
    let env = crate::config::Environment::from_pairs([("EVY_CHAT_MODEL", "claude")]);
    hosted(root, crate::config::Settings::resolve(&env).unwrap())
}

/// Hermes knows Anthropic's address and the model's context itself.
#[test]
fn the_choice_of_claude_is_written_and_taken_back() {
    let tmp = tempfile::tempdir().unwrap();
    let local = adapter(tmp.path());
    launch(&local).unwrap();
    let mut before = tree(&local);

    let claude = chats_with_claude(tmp.path());
    drop(claude.write_model(&claude.model()).unwrap());
    let mut expected = before.clone();
    expected["model"] = json!({ "provider": "anthropic", "default": "claude-sonnet-5-6" });
    expected["auth"] = json!({ "adopt_external_logins": false });
    assert_eq!(tree(&claude), expected);
    let binding = launch(&claude).unwrap();
    assert_eq!(
        binding,
        profiles::binding(RuntimeKind::Hermes, &claude.model())
    );
    assert_eq!(
        tree(&claude),
        expected,
        "a launch adds none of the local model's"
    );

    drop(local.write_model(&local.model()).unwrap());
    before["auth"] = json!({});
    assert_eq!(tree(&local), before);
}

/// Hermes says it in words: its exit code is the same either way.
#[tokio::test]
async fn a_hermes_that_is_not_signed_in_to_claude_does_not_start() {
    let tmp = tempfile::tempdir().unwrap();
    let a = chats_with_claude(tmp.path());
    let version = &HOME.versions[HERMES];
    let put = |says: &str| {
        let status = format!(
            "[ \"$*\" = '-p evy auth status anthropic' ] && {{ echo 'anthropic: {says}'; exit; }}\n"
        );
        put_running_with(&a, version, &status);
    };
    put("logged out");
    a.prepare(&ProgressSink::discard()).await.unwrap();
    let start = a.start(LogSink::discard(), HookEndpoint::fixture().into());
    let refused = failure(start.await);
    let (data, program) = (a.layout.hermes_data(), a.programs.home().join(&HOME.hermes));
    let command = format!(
        "HERMES_HOME='{}' '{}' -p evy auth add anthropic --type oauth",
        data.display(),
        program.display()
    );
    assert!(refused.ends_with(&command), "{refused}");
    assert!(a.gateway.lock().await.is_none(), "nothing runs");
    let programs = a.programs.in_use().await.unwrap();
    let claude = profiles::binding(RuntimeKind::Hermes, &a.model());
    let mine = hosted(tmp.path(), crate::config::Settings::defaults());
    mine.check_signed_in(&programs, &mine.model(), &claude)
        .await
        .unwrap();

    put("logged in");
    let (result, group, _) = started(&a).await;
    drop(result.unwrap());
    a.stop().await.unwrap();
    assert_nothing_left(&a, group).await;
}
