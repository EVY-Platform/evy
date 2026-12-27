use anyhow::anyhow;

use super::*;
use crate::config::Settings;
use crate::runtime::fake_home::{self, HOME};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    home: String,
    choices: Vec<ChoiceCase>,
    replies: Vec<ReplyCase>,
    probe: ProbeCase,
    server: ServerTemplate,
    /// One row per browser and OS; the profile path is the only part that varies.
    servers: Vec<ServerCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerTemplate {
    leading_args: Vec<String>,
    trailing_args: Vec<String>,
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoiceCase {
    name: String,
    os: Os,
    default_id: Option<String>,
    /// Paths that exist.
    installed: Vec<String>,
    /// `None`: no browser.
    expect: Option<Browser>,
    user_data_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyCase {
    os: Os,
    reply: String,
    expect: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeCase {
    answers: String,
    reply: String,
    fails: String,
    hangs: String,
    limit_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerCase {
    os: Os,
    browser: Browser,
    /// Follows `leading_args` and precedes `trailing_args`.
    profile: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/browser.json"
    ))
    .unwrap()
}

#[test]
fn the_catalog_loads() {
    assert!(!CATALOG.browsers.is_empty());
}

#[test]
fn the_owners_default_browser_wins_and_installed_ones_follow() {
    let f = fixture();
    for case in &f.choices {
        let installed = |path: &Path| case.installed.iter().any(|p| Path::new(p) == path);
        let chosen = choose(case.os, &f.home, case.default_id.as_deref(), installed);
        match (&case.expect, chosen) {
            (Some(browser), Some(choice)) => {
                assert_eq!(choice.browser, *browser, "{}", case.name);
                assert_eq!(
                    choice.user_data_dir,
                    PathBuf::from(case.user_data_dir.as_deref().unwrap()),
                    "{}",
                    case.name
                );
            }
            (None, None) => {}
            (want, got) => panic!("{}: want {want:?}, got {got:?}", case.name),
        }
    }
}

#[tokio::test]
async fn the_chrome_fix_installs_once_and_says_why_it_could_not() {
    for os in Os::ALL {
        let here = std::cell::Cell::new(false);
        let find = || here.get();
        let install = async || {
            assert!(!here.replace(true), "installed once");
            Ok(())
        };
        install_browser(os, find, Some(install())).await.unwrap();
        install_browser(os, find, Some(install())).await.unwrap();

        here.set(false);
        let text = |error: anyhow::Error| format!("{error:#}");
        let fails = async { Err(anyhow!("no network")) };
        let failed = install_browser(os, find, Some(fails)).await.unwrap_err();
        assert_eq!(text(failed), "no network");
        let useless = async { Ok(()) };
        let still = install_browser(os, find, Some(useless)).await.unwrap_err();
        let nothing = None::<std::future::Ready<Result<()>>>;
        let none = install_browser(os, find, nothing).await.unwrap_err();
        for error in [still, none].map(text) {
            assert_eq!(error, none_installed(os, ARCH));
        }
    }
    assert!(!CATALOG.app_install.contains_key(&Os::Linux));
}

/// Edge has no build for Linux on arm64.
#[test]
fn what_to_install_by_hand_is_what_there_is_for_this_computer() {
    let chrome = &CATALOG.browsers[&Browser::Chrome].label;
    let edge = &CATALOG.browsers[&Browser::Edge].label;
    for (os, arch, asked) in [
        (Os::Linux, "x86_64", "Install one and ask again"),
        (Os::Linux, ARM64, "Install Chrome and ask again"),
        (Os::Macos, ARM64, "install either one yourself"),
    ] {
        let text = none_installed(os, arch);
        assert!(text.ends_with(asked), "{text}");
        assert!(text.contains(chrome) && text.contains(edge), "{text}");
    }
}

/// As Ubuntu names Chrome as the default browser.
#[test]
fn the_catalog_knows_chromes_linux_desktop_id() {
    let ids = &CATALOG.browsers[&Browser::Chrome].ids[&Os::Linux];
    assert!(ids.iter().any(|id| id == "com.google.Chrome.desktop"));
}

/// Only a look: nothing is installed by it.
#[test]
fn a_browser_i_have_is_found_by_its_paths() {
    let home = tempfile::tempdir().unwrap();
    let owner = HostEnvironment::from_vars([("HOME".into(), home.path().into())]);
    let config = HostConfig::new("browser", home.path(), idle_target(home.path()));
    let browsers = OwnersBrowsers::new(&config, &owner).unwrap();
    let os = Os::current().unwrap();
    assert_eq!(
        browsers.by_hand().is_none(),
        CATALOG.app_install.contains_key(&os)
    );
    let its = CATALOG.app_install.get(&os).map(|install| install.browser);
    let place = its.and_then(|browser| {
        let places = &CATALOG.browsers[&browser].installed[&os];
        places
            .iter()
            .find_map(|place| place.strip_prefix("{home}/"))
    });
    let before = browsers.any();
    if let Some(place) = place {
        std::fs::create_dir_all(home.path().join(place)).unwrap();
        assert!(browsers.any());
    }
    // The browsers of this computer itself are for every home.
    assert_eq!(before, installed(os, "/nowhere"));
}

#[test]
fn no_browser_names_the_expected_profile_folder() {
    let home = fixture().home;
    let programs = fake_home::programs(Path::new("home"));
    for os in Os::ALL {
        let evys = CATALOG.app_install.get(&os).map(|install| install.browser);
        let browser = evys.unwrap_or(CATALOG.preference[0]);
        let choice = expected(os, &home);
        assert_eq!(choice.browser, browser);
        assert_eq!(
            choice.user_data_dir,
            with_own_folder(browser, os, &home).user_data_dir
        );
        let server = server(&choice, &programs, "/usr/bin").unwrap();
        let folder = choice.user_data_dir.to_str().unwrap();
        assert!(server.args.iter().any(|arg| arg.contains(folder)));
    }

    let data = tempfile::tempdir().unwrap();
    let (native, _) = hosted(data.path());
    let launched = native.launch(None, Ok(&programs));
    // The home of this owner is not known, so neither is that folder.
    launched.unwrap_err();
    let owner = [("PATH", "/usr/bin"), ("HOME", home.as_str())];
    let owner = HostEnvironment::from_vars(owner.map(|(name, value)| (name.into(), value.into())));
    let config = HostConfig::new("browser", data.path(), idle_target(data.path()));
    let holds = InstallHolds::default();
    let native = NativeLaunch::new(RuntimeKind::Hermes, &config, owner, holds);
    let BrowserTools::On { server, installed } =
        native.launch(None, Ok(&programs)).unwrap().browser
    else {
        panic!("the server is there");
    };
    assert!(!installed);
    let folder = expected(Os::current().unwrap(), &home).user_data_dir;
    let folder = folder.to_str().unwrap();
    assert!(server.args.iter().any(|arg| arg.contains(folder)));
}

#[test]
fn the_default_browser_is_read_from_each_os_reply() {
    for case in fixture().replies {
        assert_eq!(
            default_id(case.os, &case.reply),
            case.expect,
            "{}",
            case.reply
        );
    }
}

#[tokio::test]
async fn a_default_browser_the_os_does_not_name_in_time_is_unknown() {
    let case = fixture().probe;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_str().unwrap();
    let owner = HostEnvironment::from_process();
    let probe = |script: &str| DefaultProbe {
        program: vec!["/bin/sh".into()],
        args: vec!["-c".to_owned(), script.to_owned()],
        reply: ProbeReply::Line,
    };
    let mut settings = *Settings::defaults().install();
    let answer = ask(&probe(&case.answers), home, &owner, &settings).await;
    assert_eq!(answer.as_deref(), Some(case.reply.as_str()));
    assert_eq!(
        ask(&probe(&case.fails), home, &owner, &settings).await,
        None
    );
    settings.default_browser_timeout = std::time::Duration::from_millis(case.limit_ms);
    assert_eq!(
        ask(&probe(&case.hangs), home, &owner, &settings).await,
        None
    );
}

#[test]
fn server_flags_render_per_browser_and_os() {
    let f = fixture();
    let programs = fake_home::programs(Path::new("home"));
    for case in &f.servers {
        let mut args = f.server.leading_args.clone();
        args.push(case.profile.clone());
        args.extend(f.server.trailing_args.iter().cloned());
        let choice = BrowserChoice {
            browser: case.browser,
            user_data_dir: PathBuf::from(evy_contracts::fill(
                &CATALOG.browsers[&case.browser].user_data_dir[&case.os],
                &[(CATALOG.placeholders.home.as_str(), f.home.as_str())],
            )),
        };
        let mut server = server(&choice, &programs, "/usr/bin").unwrap();
        assert_eq!(
            server.args,
            args,
            "{:?} on {}",
            case.browser,
            case.os.as_str()
        );
        assert!(server.env.remove("PATH").is_some());
        assert_eq!(server.env, f.server.env);
        let (entry, rules) = (
            &CATALOG.browsers[&case.browser],
            &CATALOG.servers[&server.name],
        );
        for (marker, hint) in [
            (&rules.unreachable[0], Hint::First(&entry.first_step)),
            (&rules.waiting[0], Hint::Waiting(&entry.waiting_step)),
        ] {
            let reply = format!("Error: {marker}.");
            assert_eq!(server.first_step.needed_for(&reply), Some(hint));
        }
        assert_eq!(server.first_step.needed_for(&entry.first_step), None);
    }
}

/// The browser tools of a host whose programs are in a home of its own, and that home.
fn hosted(data: &Path) -> (NativeLaunch, PathBuf) {
    let mut config = HostConfig::new("browser", data, idle_target(data));
    let home = fake_home::home_of(data);
    config.install_home = Some(home.clone());
    let owner = HostEnvironment::from_vars([("PATH".into(), "/usr/bin:/bin".into())]);
    let native = NativeLaunch::new(RuntimeKind::Hermes, &config, owner, InstallHolds::default());
    (native, home)
}

fn on(launch: LaunchGroups) -> BrowserServer {
    match launch.browser {
        BrowserTools::On { server, installed } => {
            assert!(installed);
            server
        }
        BrowserTools::Off(off) => panic!("{off:?}"),
    }
}

fn off(launch: LaunchGroups) -> Off {
    match launch.browser {
        BrowserTools::On { server, .. } => panic!("{server:?}"),
        BrowserTools::Off(off) => off,
    }
}

#[tokio::test]
async fn the_browser_server_found_is_run_with_the_node_found() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    fake_home::put_browser_server(&home);
    // It answers with the Node.js that a `node` on its `PATH` is.
    let script = "#!/bin/sh\ncase $1 in --version) echo 1.17.0 ;; *) command -v node ;; esac\n";
    let server = fake_home::put(&home, &HOME.chrome_server, script);
    let progress = ProgressSink::discard();
    let launch = on(native.ensure(&progress).await.unwrap());
    assert_eq!(Path::new(&launch.command), server);
    let ran = std::process::Command::new(&launch.command)
        .args(&launch.args)
        .env_clear()
        .envs(&launch.env)
        .output()
        .unwrap();
    let node = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(Path::new(node.trim()), home.join(&HOME.node));
    assert!(launch.env["PATH"].ends_with(":/usr/bin:/bin"));
    let found = native.programs();
    assert!(
        (found.all().iter()).all(|found| found.source == evy_contracts::installs::Source::Found)
    );
}

#[tokio::test]
async fn a_missing_browser_server_is_installed_from_npm() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    fake_home::put_node(&home);
    fake_home::put(&home, &HOME.npm, &HOME.installing_npm.join("\n"));
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    // A start installs nothing.
    off(native.for_start().await.unwrap());
    assert!(!home.join("npm-calls").exists());

    let (progress, mut steps) = ProgressSink::channel();
    let launch = on(native.ensure(&progress).await.unwrap());
    let server = home.join(&HOME.chrome_server);
    assert_eq!(Path::new(&launch.command), server);
    on(native.for_start().await.unwrap());
    let node = home.join(&HOME.node);
    let values = [
        ("home", path_text(&home).unwrap()),
        ("node", path_text(&node).unwrap()),
    ];
    let calls = std::fs::read_to_string(home.join("npm-calls")).unwrap();
    assert_eq!(calls.trim(), evy_contracts::fill(&HOME.npm_call, &values));
    let step = steps.try_recv().unwrap();
    assert!(step.starts_with("installing browser support: "), "{step}");
    let installed = native.programs();
    let installed = installed.get(server_tool()).unwrap();
    assert_eq!(
        installed.source,
        evy_contracts::installs::Source::InstalledByEvy
    );
}

#[tokio::test]
async fn a_start_uses_the_browser_its_prepare_found_while_the_server_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    fake_home::put_browser_server(&home);
    let BrowserTarget::Profile(choice) = &native.target else {
        panic!("a test names its own profile");
    };
    let mut found = choice.clone();
    found.user_data_dir.push("found");
    let programs = fake_home::programs(&home);
    *native.prepared() = Some(Ok(Some(found.clone())));
    for expected in [&found, choice] {
        let launch = native.for_start().await.unwrap();
        assert_eq!(launch.groups, native.groups);
        let expected = native.launch(Some(expected), Ok(&programs)).unwrap();
        assert_eq!(launch.browser, expected.browser);
    }
    *native.prepared() = Some(Ok(Some(found)));
    std::fs::remove_file(home.join(&HOME.chrome_server)).unwrap();
    off(native.for_start().await.unwrap());
}

#[tokio::test]
async fn a_server_that_cannot_be_installed_turns_the_tools_off_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    // Its npm fails.
    fake_home::put_node(&home);
    let progress = ProgressSink::discard();
    let tried = off(native.ensure(&progress).await.unwrap());
    let why = "browser support could not be installed: npm could not install it";
    assert_eq!(tried.reason, why);
    assert!(tried.details.len() > tried.reason.len(), "{tried:?}");
    // The start after it does not look for another reason, and the next prepare tries again.
    assert_eq!(off(native.for_start().await.unwrap()), tried);
    fake_home::put(&home, &HOME.npm, &HOME.installing_npm.join("\n"));
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    // It would wait a minute after a failure.
    native.server.holds().clear_hold(server_tool(), None);
    on(native.ensure(&progress).await.unwrap());
}

#[tokio::test]
async fn an_install_of_the_server_that_i_end_leaves_the_rest_of_the_prepare() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    fake_home::put_node(&home);
    fake_home::put(&home, &HOME.npm, "#!/bin/sh\nexec tail -f /dev/null\n");
    assert!(native.install().is_none());
    let (progress, mut steps) = ProgressSink::channel();
    let ensure = native.ensure(&progress);
    let stop = async {
        steps.recv().await.unwrap();
        native.install().unwrap().stop("I stopped it".to_owned());
    };
    let (launch, ()) = tokio::join!(ensure, stop);
    let ended = off(launch.unwrap());
    assert_eq!(ended.reason, "I stopped it");
    assert!(native.install().is_none(), "none runs any more");
}

/// Hermes itself needs no Node.js.
#[tokio::test]
async fn a_hermes_only_home_gets_node_for_the_browser_server() {
    let dir = tempfile::tempdir().unwrap();
    let (native, home) = hosted(dir.path());
    let hermes = deps::registry().unwrap().agent_tools(RuntimeKind::Hermes);
    assert!(!hermes.unwrap().contains(&NODE));
    // Held, so that the install that is due does not go to the network.
    let holds = native.server.holds();
    holds.hold(NODE, evy_contracts::messages::HoldReason::Stopped);
    let waits = off(native.ensure(&ProgressSink::discard()).await.unwrap());
    assert!(waits.reason.starts_with("Node.js "), "{waits:?}");
    // With it there, the server is what comes next.
    holds.clear_hold(NODE, Some(&evy_contracts::messages::HoldReason::Stopped));
    fake_home::put_node(&home);
    fake_home::put(&home, &HOME.npm, &HOME.installing_npm.join("\n"));
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let server = on(native.ensure(&ProgressSink::discard()).await.unwrap());
    let node = home.join(&HOME.node);
    let folder = node.parent().unwrap().to_str().unwrap();
    assert!(server.env["PATH"].starts_with(folder));
}
