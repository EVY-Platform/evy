//! The packaged tools, installed from a local server into a folder that stands for this computer.

mod site;

use std::os::unix::fs::symlink;
use std::sync::atomic::Ordering;

use evy_contracts::installs::Source;
use evy_test_support::timing::TIMING;
use evy_test_support::waits;

use super::*;
use crate::process_group::group_alive;
use crate::store::Store;
use site::{Computer, FX, lines};

#[tokio::test]
async fn a_found_program_reports_its_version() {
    let computer = Computer::new().await;
    computer.put_node(&FX.newest);
    computer.put(".local/bin/pi", "echo 1.11.0");
    computer.put(
        ".local/bin/hermes",
        "echo 'Hermes Agent v0.22.4 (2026.5.1)'",
    );
    let adapter = computer.put("lib/pi-acp/dist/index.js", "exit 1");
    let package = computer.path("lib/pi-acp/package.json");
    std::fs::write(package, r#"{"version":"0.0.35"}"#).unwrap();
    symlink(adapter, computer.path(".local/bin/pi-acp")).unwrap();
    for (tool, version) in [
        ("node", FX.newest.as_str()),
        ("pi", "1.11.0"),
        ("pi-acp", "0.0.35"),
        ("hermes", "0.22.4"),
    ] {
        let programs = computer.ensure(tool).await.unwrap();
        let program = programs.get(tool).unwrap();
        assert_eq!(program.version.as_deref(), Some(version), "{tool}");
        assert_eq!(program.source, Source::Found);
    }
    assert_eq!(computer.site.asked(), [""; 0]);
}

/// Hermes goes on after its version, to look online for a newer one.
#[tokio::test]
async fn a_program_that_goes_on_after_its_version_is_found_and_ended() {
    let mut computer = Computer::new().await;
    computer.make_fifo("go");
    let (waits, notes) = FX.waiting_installer.split_last().unwrap();
    let script = format!("{}\necho 'Hermes Agent v1.1.1'\n{waits}", notes.join("\n"));
    computer.put(".local/bin/hermes", &script);
    computer.limit_checks(FX.check_settle);
    let programs = computer.ensure("hermes").await.unwrap();
    let hermes = programs.get("hermes").unwrap();
    assert_eq!(hermes.version.as_deref(), Some("1.1.1"));
    assert_eq!(hermes.source, Source::Found);
    let group = computer.installer().await.as_raw_pid().unsigned_abs();
    waits::until("the program's group ends", TIMING.timeout(), || {
        !group_alive(group)
    })
    .await;
}

#[tokio::test]
async fn a_program_that_prints_no_version_is_passed_over() {
    let computer = Computer::new().await;
    computer.put("usr/local/bin/hermes", "echo 'Hermes Agent v1.1.1'");
    for other in [
        "echo 0.4.2",
        "echo 'Hermes Agent v'",
        "echo 'Hermes Agent vNext'",
        "echo 'Hermes Agent v1'",
        "echo 'Hermes Agent v1.1.0'; exit 1",
        "echo 'Hermes Agent v1.1.0' >&2",
        "echo; echo 'Hermes Agent v1.1.0'",
        "exit 0",
    ] {
        computer.put(".local/bin/hermes", other);
        let programs = computer.ensure("hermes").await.unwrap();
        let version = &programs.get("hermes").unwrap().version;
        assert_eq!(version.as_deref(), Some("1.1.1"), "{other}");
    }
    assert_eq!(computer.site.asked(), [""; 0]);
}

#[tokio::test]
async fn a_node_older_than_the_minimum_is_passed_over() {
    for (version, source) in [
        ("22.18.9", Source::InstalledByEvy),
        ("22.19.0", Source::Found),
    ] {
        let computer = Computer::new().await;
        computer.put("usr/local/bin/node", &format!("echo v{version}"));
        computer.put("usr/local/bin/npm", "");
        let programs = computer.ensure("node").await.unwrap();
        assert_eq!(programs.get("node").unwrap().source, source, "{version}");
    }
}

/// Debian packages npm apart from Node.js.
#[tokio::test]
async fn a_node_without_npm_beside_it_is_passed_over() {
    let computer = Computer::new().await;
    computer.put("usr/local/bin/node", "echo v24.0.0");
    let programs = computer.ensure("node").await.unwrap();
    let node = programs.get("node").unwrap();
    assert_eq!(node.source, Source::InstalledByEvy);
    assert_eq!(node.program, computer.path(&FX.node_folder).join("node"));

    computer.put("usr/local/bin/npm", "");
    computer.remove(&format!("{}/npm", FX.node_folder));
    let programs = computer.ensure("node").await.unwrap();
    let node = programs.get("node").unwrap();
    assert_eq!(node.source, Source::Found);
    assert_eq!(node.program, computer.path("usr/local/bin/node"));
}

#[tokio::test]
async fn a_named_program_that_fails_is_an_error_not_a_search() {
    let mut computer = Computer::new().await;
    computer.put(".local/bin/hermes", "echo 'Hermes Agent v1.1.1'");
    let other = computer.put("mine/other", "echo 'another program'");
    let missing = computer.path("mine/missing");
    for (named, why) in [(&other, "another program"), (&missing, "no such file")] {
        computer.set("EVY_HERMES", named);
        let failed = computer.ensure("hermes").await.unwrap_err();
        for part in ["EVY_HERMES", named.to_str().unwrap(), why] {
            assert!(failed.message.contains(part), "{}", failed.message);
        }
        assert!(failed.programs.all().is_empty());
    }
    assert_eq!(computer.site.asked(), [""; 0]);

    let mine = computer.put("mine/hermes", "echo 'Hermes Agent v1.0.0'");
    computer.set("EVY_HERMES", &mine);
    let programs = computer.ensure("hermes").await.unwrap();
    assert_eq!(programs.get("hermes").unwrap().program, mine);
}

#[tokio::test]
async fn a_tools_needs_are_ensured_first_and_lead_its_path() {
    let computer = Computer::new().await;
    let programs = computer.ensure("pi-acp").await.unwrap();
    let names: Vec<&str> = programs.all().iter().map(|p| p.tool.as_str()).collect();
    assert_eq!(names, ["node", "pi", "pi-acp"]);
    let node = computer.path(&FX.node_folder);
    assert_eq!(programs.folder("node").unwrap(), node);
    // Pi's installer, npm and the check of Pi each found that Node.js.
    let with = format!("with node {}/node", node.display());
    let calls = computer.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls.iter().all(|call| call.ends_with(&with)), "{calls:?}");
    let checked = std::fs::read_to_string(computer.path("checked-with")).unwrap();
    assert_eq!(Path::new(checked.trim()), node.join("node"));
}

#[tokio::test]
async fn the_newest_lts_is_taken_from_the_index() {
    let computer = Computer::new().await;
    let (progress, mut steps) = ProgressSink::channel();
    let programs = computer.toolset("node").ensure(&progress).await.unwrap();
    let node = programs.get("node").unwrap();
    assert_eq!(node.version.as_ref(), Some(&FX.newest));
    assert_eq!(node.source, Source::InstalledByEvy);
    assert_eq!(node.program, computer.path(&FX.node_folder).join("node"));
    let shown = steps.try_recv().unwrap();
    assert!(shown.starts_with("installing Node.js: "), "{shown}");
    let work = computer.config.layout().system_install_dir("node");
    assert!(!work.exists(), "the downloads are removed");
}

/// What Pi's own installer or an earlier install put there.
#[tokio::test]
async fn a_new_release_takes_over_the_link_and_leaves_the_old_one() {
    let computer = Computer::new().await;
    let folder = computer.path(".local/share/pi-node");
    computer.put(".local/share/pi-node/old/bin/node", "echo v20.0.0");
    symlink(folder.join("old"), folder.join("current")).unwrap();
    let programs = computer.ensure("node").await.unwrap();
    assert_eq!(programs.all()[0].version.as_ref(), Some(&FX.newest));
    let mut names: Vec<String> = (std::fs::read_dir(&folder).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    let release = computer.site.archive_name.trim_end_matches(".tar.gz");
    assert_eq!(names, ["current", release, "old"]);
}

#[tokio::test]
async fn a_download_that_does_not_match_its_published_sum_installs_nothing() {
    let computer = Computer::new().await;
    let zeros = "0".repeat(64);
    let name = &computer.site.archive_name;
    for (sums, why) in [
        (format!("{zeros}  {name}\n"), "does not match"),
        (format!("{zeros}  other.tar.gz\n"), "no SHA-256"),
    ] {
        computer.site.replace("SHASUMS256.txt", sums);
        let failed = computer.ensure("node").await.unwrap_err();
        let error = format!("{:#}", failed.error);
        assert!(error.contains(why), "{error}");
        assert!(!computer.path(".local/share/pi-node").exists());
    }
}

#[tokio::test]
async fn an_installer_over_its_size_limit_is_not_run() {
    let computer = Computer::new().await;
    let ran = computer.path("ran");
    let script = "touch \"$HOME/ran\"\n";
    let limit = computer.installer_limit("hermes");
    let padded = |size: usize| script.to_owned() + &"#".repeat(size - script.len());

    computer.site.replace("install.sh", padded(limit));
    computer.ensure("hermes").await.unwrap_err();
    std::fs::remove_file(&ran).expect("within the limit it runs");

    computer.site.replace("install.sh", padded(limit + 1));
    let failed = computer.ensure("hermes").await.unwrap_err();
    let error = format!("{:#}", failed.error);
    assert!(error.contains("larger than allowed"), "{error}");
    assert!(!ran.exists());
}

#[tokio::test]
async fn a_host_with_its_own_home_looks_nowhere_else() {
    let mut computer = Computer::new().await;
    // On the owner's `PATH`, but not in a place of the host's own home where it looks.
    let theirs = computer.put("elsewhere/hermes", "echo 'Hermes Agent v1.0.0'");
    computer.set("PATH", &computer.path("elsewhere"));
    let mut itself = computer.config.clone();
    itself.install_home = None;
    let mut tools = computer.toolset_of("hermes", &itself);
    let programs = tools.ensure(&ProgressSink::discard()).await.unwrap();
    assert_eq!(programs.get("hermes").unwrap().program, theirs);

    let programs = computer.ensure("hermes").await.unwrap();
    let installed = &programs.get("hermes").unwrap().program;
    assert_eq!(installed, &computer.path(".local/bin/hermes"));
}

#[tokio::test]
async fn installers_run_with_no_terminal_and_only_the_allowed_environment() {
    let computer = Computer::new().await;
    computer.ensure("hermes").await.unwrap();
    let seen = std::fs::read_to_string(computer.path("environment")).unwrap();
    let mut names: Vec<&str> = (seen.lines())
        .filter_map(|line| Some(line.split_once('=')?.0))
        .filter(|name| !FX.shell_adds.iter().any(|added| added == name))
        .collect();
    names.sort_unstable();
    assert_eq!(names, FX.passed);
    let home = format!("HOME={}", computer.path("").display());
    let home = home.trim_end_matches('/');
    assert!(seen.lines().any(|line| line == home), "{seen}");

    // Only the first process of a new session has the session's id, and a new session has no
    // terminal.
    computer.remove(".local/bin/hermes");
    computer
        .site
        .replace("install.sh", lines(&FX.waiting_installer));
    computer.make_fifo("go");
    let mut tools = computer.toolset("hermes");
    let progress = ProgressSink::discard();
    let look = async {
        let installer = computer.installer().await;
        let session = rustix::process::getsid(Some(installer)).unwrap();
        // A line, since a reader on macOS can miss the end of a pipe that is closed at once.
        std::fs::write(computer.path("go"), "go\n").unwrap();
        assert_eq!(session, installer);
    };
    let (ended, ()) = tokio::join!(tools.ensure(&progress), look);
    let error = ended.unwrap_err().error.to_string();
    assert!(error.contains("in none of its places"), "{error}");
}

#[tokio::test]
async fn an_installer_that_takes_too_long_is_ended_with_all_it_started() {
    let mut computer = Computer::new().await;
    computer
        .site
        .replace("install.sh", lines(&FX.waiting_installer));
    computer.make_fifo("go");
    computer.limit_steps(FX.step_limit);
    let failed = computer.ensure("hermes").await.unwrap_err();
    let error = format!("{:#}", failed.error);
    assert!(error.contains("took longer than"), "{error}");
    let group = computer.installer().await.as_raw_pid().unsigned_abs();
    waits::until("the installer's group ends", TIMING.timeout(), || {
        !group_alive(group)
    })
    .await;
}

#[tokio::test]
async fn pi_is_installed_by_its_official_installer() {
    let computer = Computer::new().await;
    let programs = computer.ensure("pi").await.unwrap();
    let pi = programs.get("pi").unwrap();
    assert_eq!(pi.version.as_deref(), Some("1.11.0"));
    assert_eq!(pi.source, Source::InstalledByEvy);
    assert_eq!(pi.program, computer.path(".local/bin/pi"));
    let asked = computer.site.asked();
    assert_eq!(asked.last().unwrap(), "/1/install.sh");
}

#[tokio::test]
async fn pi_acp_is_installed_from_npm_with_the_node_found() {
    let computer = Computer::new().await;
    let node = computer.put_node(&FX.newest);
    let npm = lines(&FX.node["bin/npm"]);
    computer.put(&format!("{}/npm", FX.node_folder), &npm);
    computer.put(".local/bin/pi", "echo 1.11.0");
    for (tool, version) in [("pi-acp", "0.0.36"), ("chrome-devtools-mcp", "1.17.0")] {
        let programs = computer.ensure(tool).await.unwrap();
        let installed = programs.get(tool).unwrap();
        assert_eq!(installed.version.as_deref(), Some(version));
        assert_eq!(installed.source, Source::InstalledByEvy);
        let call = format!(
            "npm install -g --prefix {} {} {tool} with node {}",
            computer.path(".local").display(),
            FX.npm_flags,
            node.display()
        );
        assert_eq!(computer.calls().last(), Some(&call));
    }
    // npm's own files are the install's, not the owner's.
    let files = std::fs::read_to_string(computer.path("npm-files")).unwrap();
    assert_eq!(files.lines().count(), 6);
    let layout = computer.config.layout();
    for file in files.lines().map(Path::new) {
        let own = ["pi-acp", "chrome-devtools-mcp"]
            .iter()
            .any(|tool| file.starts_with(layout.system_install_dir(tool)));
        assert!(own, "{}", file.display());
    }
}

#[tokio::test]
async fn hermes_is_installed_by_its_official_installer() {
    let computer = Computer::new().await;
    let programs = computer.ensure("hermes").await.unwrap();
    let hermes = programs.get("hermes").unwrap();
    assert_eq!(hermes.version.as_deref(), Some("1.1.1"));
    assert_eq!(hermes.source, Source::InstalledByEvy);
    assert_eq!(computer.calls(), [format!("hermes {}", FX.hermes_flags)]);
}

#[tokio::test]
async fn hermes_without_git_fails_and_says_what_to_install() {
    let computer = Computer::new().await;
    // On a Mac without the developer tools, `git` is there and fails.
    computer.put("stub/git", "exit 1");
    for folder in ["nothing", "stub"] {
        let mut tools = computer.toolset_on("hermes", &computer.path(folder));
        let failed = tools.ensure(&ProgressSink::discard()).await.unwrap_err();
        let message = failed.message;
        let told = "Hermes could not be installed: it needs Git";
        assert!(message.starts_with(told), "{message}");
        #[cfg(target_os = "macos")]
        assert!(message.contains("xcode-select --install"), "{message}");
        #[cfg(target_os = "linux")]
        assert!(message.contains("Install the package git"), "{message}");
    }
    assert_eq!(computer.site.asked(), [""; 0]);
}

#[tokio::test]
async fn evy_remembers_which_programs_it_installed() {
    let computer = Computer::new().await;
    computer.put_node(&FX.newest);
    let busy = &computer.config.settings.engine().store;
    let store = Store::open(&computer.path("evy.db"), busy).unwrap();
    let remember = |programs: &Programs| -> Vec<Source> {
        (programs.all().iter().cloned())
            .map(|program| store.remember_program(program).unwrap().source)
            .collect()
    };
    let expected = [Source::Found, Source::InstalledByEvy];
    let first = computer.ensure("pi").await.unwrap();
    assert_eq!(remember(&first), expected);
    // The next start finds both, and Pi is still EVY's.
    let next = computer.ensure("pi").await.unwrap();
    assert_eq!(next.get("pi").unwrap().source, Source::Found);
    assert_eq!(remember(&next), expected);

    // What was installed before another tool failed is reported too.
    let computer = Computer::new().await;
    computer.site.replace("install.sh", "exit 1");
    let failed = computer.ensure("pi").await.unwrap_err();
    let [node] = failed.programs.all() else {
        panic!("{failed:?}");
    };
    assert_eq!(node.tool, "node");
    assert_eq!(node.source, Source::InstalledByEvy);
}

#[tokio::test]
async fn two_hosts_installing_at_once_install_once() {
    let computer = Computer::new().await;
    let mut other = computer.config.clone();
    other.data_dir = computer.path("other-data");
    let mut first = computer.toolset("pi-acp");
    let mut second = computer.toolset_of("pi-acp", &other);
    let progress = ProgressSink::discard();
    let (first, second) = tokio::join!(first.ensure(&progress), second.ensure(&progress));
    let place = |programs: Programs| programs.get("pi-acp").unwrap().program.clone();
    assert_eq!(place(first.unwrap()), place(second.unwrap()));
    assert_eq!(computer.calls().len(), 2, "{:?}", computer.calls());
    let asked = computer.site.asked();
    let archives = asked.iter().filter(|path| path.ends_with(".tar.gz"));
    assert_eq!(archives.count(), 1);
}

#[tokio::test]
async fn a_condemned_program_is_installed_again_and_what_it_needs_stays() {
    let mut computer = Computer::new().await;
    let mut tools = computer.toolset("pi-acp");
    let progress = ProgressSink::discard();
    let missing = tools.locate().await.unwrap_err().to_string();
    assert_eq!(missing, "Node.js is not installed yet");
    let first = tools.ensure(&progress).await.unwrap();
    let installed = first.get("pi-acp").unwrap();
    let adapter = installed.program.clone();
    assert_eq!(tools.locate().await.unwrap().all().len(), 3);

    tools.condemn(installed).await.unwrap();
    let missing = tools.locate().await.unwrap_err().to_string();
    assert_eq!(missing, "Pi's ACP adapter is not installed yet");
    let again = tools.ensure(&progress).await.unwrap();
    let sources = again.all().iter().map(|program| program.source);
    let expected = [Source::Found, Source::Found, Source::InstalledByEvy];
    assert_eq!(sources.collect::<Vec<_>>(), expected);
    assert_eq!(again.get("pi-acp").unwrap().program, adapter);

    // EVY installs nothing in the place of a program I name.
    computer.set("EVY_PI_ACP", &adapter);
    let named = computer.toolset("pi-acp").condemn(installed).await;
    let error = named.unwrap_err().to_string();
    assert!(error.contains("EVY_PI_ACP"), "{error}");
    assert!(adapter.exists());
}

/// The owner's own profile is in the folder of Hermes, which its installer updates where it is.
#[tokio::test]
async fn a_condemned_hermes_stays_until_its_installer_updates_it() {
    let computer = Computer::new().await;
    let progress = ProgressSink::discard();
    let mut tools = computer.toolset("hermes");
    let first = tools.ensure(&progress).await.unwrap();
    let hermes = first.get("hermes").unwrap();
    let profile = computer.put(".hermes/config", "");
    tools.condemn(hermes).await.unwrap();
    assert!(hermes.program.exists());
    // A host that ended before the install goes on with it.
    for tools in [&mut tools, &mut computer.toolset("hermes")] {
        let missing = tools.locate().await.unwrap_err().to_string();
        assert!(missing.ends_with("is not installed yet"), "{missing}");
    }
    let again = tools.ensure(&progress).await.unwrap();
    let again = again.get("hermes").unwrap();
    assert_eq!(again.source, Source::InstalledByEvy);
    assert_eq!(again.program, hermes.program);
    assert_eq!(computer.calls().len(), 2);
    assert!(profile.exists());
    tools.locate().await.unwrap();

    // One the owner updated meanwhile is another program.
    tools.condemn(again).await.unwrap();
    computer.put(".local/bin/hermes", "echo 'Hermes Agent v1.2.0'");
    let theirs = tools.ensure(&progress).await.unwrap();
    assert_eq!(theirs.get("hermes").unwrap().source, Source::Found);
    assert_eq!(computer.calls().len(), 2);
}

#[tokio::test]
async fn a_failure_is_told_with_its_causes_once() {
    let computer = Computer::new().await;
    computer.site.gone.store(true, Ordering::SeqCst);
    let mut tools = computer.toolset("hermes");
    let progress = ProgressSink::discard();
    let failed = tools.ensure(&progress).await.unwrap_err();
    let message = failed.message.clone();
    let told = format!("{:#}", failed.into_error());
    let reason = "the download of its installer stopped";
    assert!(told.starts_with(&format!("{message}: ")), "{told}");
    assert_eq!(told.matches(reason).count(), 1, "{told}");
    let held = tools.ensure(&progress).await.unwrap_err();
    assert_eq!(format!("{:#}", held.into_error()), message);
}

#[tokio::test]
async fn a_failed_install_is_held_back_until_the_tool_is_there() {
    let computer = Computer::new().await;
    computer.site.gone.store(true, Ordering::SeqCst);
    let mut tools = computer.toolset("hermes");
    let progress = ProgressSink::discard();
    let first = tools.ensure(&progress).await.unwrap_err().message;
    assert_eq!(tools.ensure(&progress).await.unwrap_err().message, first);
    assert_eq!(computer.site.asked().len(), 1);
    computer.put(".local/bin/hermes", "echo 'Hermes Agent v1.1.1'");
    tools.ensure(&progress).await.unwrap();
}
