mod observes;
mod updates;

use std::sync::atomic::Ordering;

use evy_contracts::messages::HoldReason;
use evy_test_support::environment;

use super::computer::{Computer, FX, PROGRAM, quick};
use super::spec::SCRIPTS;
use super::*;
use crate::config::Settings;
use crate::deps::installs::{InstallHolds, Installs, Look};
use crate::deps::manager::FailedChange;
use crate::store::Store;

const CONTEXT: &str = "OLLAMA_CONTEXT_LENGTH";
const HOST: &str = "OLLAMA_HOST";

async fn failed(tool: &SystemTool) -> anyhow::Error {
    tool.install(&[], &ProgressSink::discard())
        .await
        .unwrap_err()
}

async fn located(tool: &SystemTool) -> Option<Resolved> {
    tool.locate(&[]).await.unwrap()
}

fn refusal(error: &anyhow::Error) -> &Refused {
    (error.downcast_ref()).unwrap_or_else(|| panic!("not a refusal: {error:#}"))
}

#[tokio::test]
async fn ollama_is_found_before_anything_is_installed() {
    for os in Os::ALL {
        let computer = Computer::new(os).await;
        let listed = computer.put_program("usr/local/bin/ollama");
        let on_path = computer.put_program("path/ollama");
        let named = computer.put_program("named/my-ollama");
        // A folder with the program's name is not the program.
        std::fs::create_dir_all(computer.path("folder/ollama")).unwrap();
        let search_path = ["missing", "folder", "path"].map(|dir| computer.path(dir));
        for (variable, found) in [(Some(named.clone()), &named), (None, &on_path)] {
            let tool = computer.tool_with(variable, search_path.to_vec(), quick());
            let settings = quick();
            let holds = InstallHolds::default();
            let look = Installs::new(("ollama", "Ollama"), Arc::new(tool), &settings, &holds)
                .look(&[])
                .await
                .unwrap();
            let Look::Found(resolved) = look else {
                panic!("{os:?}: {look:?}");
            };
            assert_eq!(&resolved.program, found, "{os:?}");
            assert_eq!((resolved.source, resolved.version), (Source::Found, None));
        }
        assert_eq!(located(&computer.tool()).await.unwrap().program, listed);
        assert!(computer.site.asked.lock().unwrap().is_empty());
        assert_eq!(computer.calls(), [""; 0]);
    }
}

#[tokio::test]
async fn ollama_is_found_inside_the_mac_app() {
    let computer = Computer::new(Os::Macos).await;
    assert_eq!(located(&computer.tool()).await, None);
    let program = computer.put_program(&FX.mac_app);
    assert_eq!(located(&computer.tool()).await.unwrap().program, program);
}

#[tokio::test]
async fn a_missing_ollama_is_installed_from_the_official_source() {
    for os in Os::ALL {
        let computer = Computer::new(os).await;
        let (progress, mut steps) = ProgressSink::channel();
        let installed = computer.tool().install(&[], &progress).await.unwrap();
        assert_eq!(installed.source, Source::InstalledByEvy, "{os:?}");
        assert_eq!(installed.version.as_deref(), Some(FX.version.as_str()));
        let text = std::fs::read_to_string(&installed.program).unwrap();
        match os {
            // The server checked that the download has the official address.
            Os::Macos => {
                assert_eq!(installed.program, computer.path(&FX.mac_app));
                assert_eq!(text, PROGRAM);
                let checked = computer.calls().remove(1);
                assert!(checked.contains(&FX.signature["required"]), "{checked}");
            }
            // The words given to `pkexec`: no file but the shell, whose script has that address.
            Os::Linux => {
                assert_eq!(text, SCRIPTS[0].1);
                let calls = computer.calls().join("\n");
                assert!(
                    calls.starts_with("pkexec /bin/sh -c #!/bin/sh\n"),
                    "{calls}"
                );
                let script_ends = " evy-install-ollama http";
                assert_eq!(calls.matches(script_ends).count(), 1, "{calls}");
                let work = computer.path("work").display().to_string();
                assert!(!calls.contains(&work), "{calls}");
            }
        }
        let shown: Vec<String> = std::iter::from_fn(|| steps.try_recv().ok()).collect();
        assert_eq!(&shown, FX.steps.get(os));
        assert!(!computer.path("work").exists(), "the downloads are removed");
    }
}

#[tokio::test]
async fn a_download_that_stops_is_told_as_one() {
    let computer = Computer::new(Os::Macos).await;
    computer.site.gone.store(true, Ordering::SeqCst);
    let error = failed(&computer.tool()).await;
    assert_eq!(error.to_string(), "the download stopped");
    assert!(format!("{error:#}").contains("404"), "{error:#}");
    let failed = FailedChange::new(error, String::new());
    assert_eq!(failed.held, Some(HoldReason::Network));
    assert_eq!(computer.calls(), [""; 0]);
    assert!(!computer.path("work").exists());
}

async fn refuses_the_signature(computer: &Computer, says: &str) {
    let error = failed(&computer.tool()).await;
    assert_eq!(
        error.to_string(),
        "the download is not signed by Ollama's makers"
    );
    assert!(format!("{error:#}").contains(says), "{error:#}");
    assert!(!computer.path("Applications/Ollama.app").exists());
    let calls = computer.calls();
    let ran = |name: &str| calls.iter().any(|call| call.starts_with(name));
    assert!(!ran("mv ") && !ran("open "), "{calls:?}");
}

#[tokio::test]
async fn an_unsigned_download_is_refused() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool("usr/bin/codesign", &FX.signature["refused"]);
    refuses_the_signature(&computer, "not signed at all").await;
}

/// The packaged command line, run by the real program.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn codesign_refuses_an_app_that_ollamas_makers_did_not_sign() {
    for (unpacked, says) in [
        ("unsigned", "not signed at all"),
        (
            "signed_by_another",
            "failed to satisfy specified code requirement",
        ),
    ] {
        let computer = Computer::new(Os::Macos).await;
        computer.put_tool("usr/bin/codesign", &FX.signature["checked"]);
        computer.put_tool("usr/bin/ditto", &FX.signature[unpacked]);
        refuses_the_signature(&computer, says).await;
    }
}

#[tokio::test]
async fn the_mac_install_asks_for_no_password() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool("usr/bin/osascript", &FX.osascript["asks"]);
    computer
        .tool()
        .install(&[], &ProgressSink::discard())
        .await
        .unwrap();
    let calls = computer.calls();
    assert!(calls.iter().any(|call| call.starts_with("mv ")));
    assert!(
        !calls.iter().any(|call| call.starts_with("osascript")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn an_account_that_may_not_write_to_applications_is_asked_for_a_password() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool("usr/bin/osascript", &FX.osascript["asks"]);
    computer.restrict_applications();
    let tool = computer.tool();
    let installed = tool.install(&[], &ProgressSink::discard()).await.unwrap();
    assert_eq!(installed.program, computer.path(&FX.mac_app));
    let asked = |call: &&String| call.starts_with("osascript");
    // The move alone, and the prompt's own program gives it on word for word.
    assert_eq!(computer.calls().iter().filter(asked).count(), 1);
}

#[tokio::test]
async fn an_ollama_evy_installs_serves_the_configured_context_at_the_configured_address() {
    for os in Os::ALL {
        let computer = Computer::new(os).await;
        computer
            .tool()
            .install(&[], &ProgressSink::discard())
            .await
            .unwrap();
        let calls = computer.calls();
        let at = |text: &str| calls.iter().position(|call| call.contains(text));
        match os {
            Os::Macos => {
                for (name, value) in [(CONTEXT, &FX.context), (HOST, &FX.host)] {
                    let set = at(&format!("launchctl setenv {name} {value}"));
                    assert!(set.is_some() && set < at("open "), "{calls:?}");
                }
            }
            Os::Linux => {
                let given = format!(" {CONTEXT}={} {HOST}={}", FX.context, FX.host);
                assert!(calls.last().unwrap().ends_with(&given), "{calls:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_closed_password_prompt_stops_the_install() {
    let linux = Computer::new(Os::Linux).await;
    linux.put_tool("usr/bin/pkexec", &FX.pkexec["closed"]);
    let mac = Computer::new(Os::Macos).await;
    mac.restrict_applications();
    mac.put_tool("usr/bin/osascript", &FX.osascript["closed"]);
    for computer in [linux, mac] {
        let error = failed(&computer.tool()).await;
        assert_eq!(refusal(&error), &Refused::Closed);
        assert_eq!(error.to_string(), "the password prompt was closed");
        assert_eq!(located(&computer.tool()).await, None);
        assert!(!computer.path("work").exists());
    }
}

#[tokio::test]
async fn the_elevated_command_gets_no_stdin() {
    use std::io::Write as _;
    let computer = Computer::new(Os::Linux).await;
    computer.put_tool("usr/bin/pkexec", &FX.pkexec["reads_input"]);
    // What this process could read must not reach the command.
    let (ours, mut theirs) = std::io::pipe().unwrap();
    theirs.write_all(b"typed into EVY").unwrap();
    drop(theirs);
    rustix::stdio::dup2_stdin(&ours).unwrap();
    computer
        .tool()
        .install(&[], &ProgressSink::discard())
        .await
        .unwrap();
    assert_eq!(std::fs::read(computer.path("input")).unwrap(), b"");
}

#[tokio::test]
async fn linux_without_a_password_prompt_fails_with_the_command_shown() {
    for installed in [true, false] {
        let computer = Computer::new(Os::Linux).await;
        if installed {
            computer.put_tool("usr/bin/pkexec", &FX.pkexec["unavailable"]);
        } else {
            std::fs::remove_file(computer.path("usr/bin/pkexec")).unwrap();
        }
        let error = failed(&computer.tool()).await.to_string();
        // What I paste holds the script itself, and names no file that could be exchanged.
        let quoted = SCRIPTS[0].1.replace('\'', "'\\''");
        let command = format!("sudo /bin/sh -c '{quoted}' evy-install-ollama http");
        assert!(error.contains(&command), "{error}");
        let end = format!(" {CONTEXT}={} {HOST}={}", FX.context, FX.host);
        assert!(error.ends_with(&end), "{error}");
        assert!(!computer.path("work").exists());
    }
}

#[tokio::test]
async fn a_mac_without_a_screen_shows_the_command_quoted_for_a_shell() {
    let computer = Computer::new(Os::Macos).await;
    computer.restrict_applications();
    computer.put_tool("usr/bin/osascript", &FX.osascript["unavailable"]);
    let mut tool = computer.tool();
    tool.place.work = computer.path("Application Support/it's");
    let error = failed(&tool).await.to_string();
    let quoted = format!(
        "mv '{}/Application Support/it'\\''s/unpacked/Ollama.app' ",
        tool.root()
    );
    assert!(error.contains(&quoted), "{error}");
}

#[tokio::test]
async fn evy_remembers_which_programs_it_installed() {
    let computer = Computer::new(Os::Macos).await;
    let db = computer.path("evy.db");
    let open = || Store::open(&db, &Settings::defaults().engine().store).unwrap();
    let tool = computer.tool();
    let installed = tool.install(&[], &ProgressSink::discard()).await.unwrap();
    assert_eq!(open().installed_program("ollama").unwrap(), None);
    open().remember_program(installed.clone()).unwrap();

    // After a restart it is still EVY's, whatever a look at a server leaves out.
    let again = computer.tool();
    let found = located(&again).await.unwrap();
    assert_eq!(
        (found.source, &found.version),
        (Source::InstalledByEvy, &None)
    );
    assert_eq!(open().remember_program(found).unwrap(), installed);
    assert_eq!(open().installed_program("ollama").unwrap(), Some(installed));

    // Another one in its place is the owner's.
    let theirs = computer.put_program(&FX.mac_app);
    let found = located(&again).await.unwrap();
    assert_eq!((found.source, &found.program), (Source::Found, &theirs));
    let saved = open().remember_program(found.clone()).unwrap();
    assert_eq!(saved.source, Source::Found);
    let error = again.condemn(&found).await.unwrap_err().to_string();
    assert!(error.contains("was replaced"), "{error}");
    assert!(theirs.exists());

    // And so is one in another place.
    let other = computer.put_program("mine/ollama");
    let renamed = computer.tool_with(Some(other.clone()), Vec::new(), quick());
    let found = located(&renamed).await.unwrap();
    let saved = open().remember_program(found).unwrap();
    assert_eq!((saved.source, saved.program), (Source::Found, other));
    assert_eq!(saved.version, None, "the version was the other program's");
}

/// A bundle without its server is no reason to move another one into it.
#[tokio::test]
async fn an_app_evy_did_not_install_is_never_installed_over() {
    let computer = Computer::new(Os::Macos).await;
    let theirs = computer.put_program("Applications/Ollama.app/Contents/MacOS/Ollama");
    for _ in 0..2 {
        let error = failed(&computer.tool()).await.to_string();
        let app = computer.path("Applications/Ollama.app");
        assert!(error.starts_with(app.to_str().unwrap()), "{error}");
        assert!(error.contains("not complete"), "{error}");
    }
    assert!(theirs.exists());
    assert_eq!(computer.calls(), [""; 0]);
    assert!(computer.site.asked.lock().unwrap().is_empty());
}

/// The Mac app replaces itself with an update as it first opens, and its server stops meanwhile.
#[tokio::test]
async fn a_server_that_restarts_is_waited_for() {
    let computer = Computer::new(Os::Macos).await;
    *computer.site.answers.lock().unwrap() = [true, true, false, true, false].into();
    let progress = ProgressSink::discard();
    computer.tool().install(&[], &progress).await.unwrap();
    let silent_at = computer.site.silent_at.lock().unwrap().unwrap();
    assert!(silent_at.elapsed() >= quick().server_settle);
}

#[tokio::test]
async fn a_server_that_never_answers_fails_the_install() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool("usr/bin/open", "exit 0");
    let mut settings = quick();
    settings.server_timeout = settings.server_settle;
    let error = failed(&computer.tool_with(None, Vec::new(), settings)).await;
    assert_eq!(error.to_string(), "it did not start");
    assert!(format!("{error:#}").contains("503"), "{error:#}");
    let placed = located(&computer.tool()).await.unwrap();
    assert_eq!(placed.source, Source::InstalledByEvy);
}

#[tokio::test]
async fn an_installer_that_leaves_no_program_fails_the_install() {
    let computer = Computer::new(Os::Linux).await;
    computer.put_tool(
        "usr/bin/pkexec",
        &format!("touch '{}'", computer.up().display()),
    );
    let error = failed(&computer.tool()).await.to_string();
    assert!(error.contains("in none of its places"), "{error}");
}

#[test]
fn a_spec_that_cannot_work_is_refused() {
    let text = Computer::spec();
    for (from, to, says) in [
        ("config/install/evy-install-ollama.sh", "lynx.sh", "lynx.sh"),
        (
            r#"["{root}/usr/local/bin", "{root}/usr/bin"]"#,
            "[]",
            "linux has no lookup",
        ),
        (
            r#"["{root}/usr/local/bin/ollama"]"#,
            "[]",
            "linux has no destinations",
        ),
        (r#""{script}""#, r#""true""#, "or neither"),
        (r#""on": ["update", "back"]"#, r#""on": []"#, "no change"),
        (r#""release": """#, r#""other": """#, "the same values"),
        (
            r#""on": ["update", "back"]"#,
            r#""on": ["update"], "prepares": true"#,
            "prepares after one",
        ),
        (
            r#""update": { "homebrew""#,
            r#""remove": ["{root}/x"], "update": { "homebrew""#,
            "is not removable",
        ),
        (
            r#""not_kept": ["{root}/usr"#,
            r#""not_kept": ["{root}/x"#,
            "does not write",
        ),
        (r#""not_kept""#, r#""keep""#, "kept without it"),
        (r#", "servers": "end_before""#, "", "when to end it"),
    ] {
        let edited = text.replace(from, to);
        assert_ne!(edited, text);
        let error = SystemSpec::parse(&edited).unwrap_err().to_string();
        assert!(error.contains(says), "{error}");
    }
}

#[test]
fn a_pinned_tool_names_one_build_for_each_processor() {
    let text = crate::deps::registry().unwrap().spec("catboost").unwrap();
    for (from, to, says) in [
        (
            r#"["x86_64"],"#,
            r#"["aarch64"],"#,
            "linux needs exactly one build",
        ),
        (
            r#""pinned": { "version": "1.2.8" }"#,
            r#""redirect": { "url": "", "prefix": "" }"#,
            "a pinned version needs",
        ),
        (
            r#""sha256": "5a0d"#,
            r#""sha256": "lynx"#,
            "needs a sha256 digest",
        ),
        (
            r#""system": "Darwin""#,
            r#""system": """#,
            "needs its platform",
        ),
        (
            r#""file": "lib"#,
            r#""file": "lynx/lib"#,
            "needs its platform",
        ),
    ] {
        let edited = text.replace(from, to);
        assert_ne!(edited, text, "{from}");
        let error = SystemSpec::parse(&edited).unwrap_err().to_string();
        assert!(error.contains(says), "{error}");
    }
}

/// The Linux script, started as `pkexec` starts it, with stand-ins for everything it would change on
/// the computer.
async fn run_script(computer: &Computer) -> std::process::Output {
    let variables = [
        format!("{CONTEXT}={}", FX.context),
        format!("{HOST}={}", FX.host),
    ];
    let arguments = FX.script.arguments.iter().chain(&variables);
    run_script_with(computer, arguments.cloned().collect()).await
}

async fn run_script_with(computer: &Computer, arguments: Vec<String>) -> std::process::Output {
    let bin = computer.path("bin");
    for name in &FX.script.borrowed {
        let real = std::env::split_paths(&environment::search_path())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap();
        std::os::unix::fs::symlink(real, bin.join(name)).unwrap();
    }
    let root = computer.path("");
    let given = [("root", path_text(&root).unwrap().trim_end_matches('/'))];
    let shell = ["/bin/sh", "-c", SCRIPTS[0].1, "evy-install-ollama"].map(str::to_owned);
    let argv: Vec<String> = (shell.into_iter())
        .chain(arguments.iter().map(|word| fill(word, &given)))
        .collect();
    let env = [
        ("PATH".into(), bin.into_os_string()),
        ("INSTALLER".into(), FX.script.arguments[0].clone().into()),
    ];
    let settings = quick();
    let limit = settings.check_timeout;
    (command::output(&settings, &argv, &root, &env, limit).await).unwrap()
}

/// What the script ran, besides the limits it runs it under.
fn ran(computer: &Computer) -> Vec<String> {
    let limits = ["timeout ", "flock "];
    let mut calls = computer.calls();
    calls.retain(|call| !limits.iter().any(|limit| call.starts_with(limit)));
    calls
}

async fn script_computer(without: &[&str], installer: &str) -> Computer {
    let computer = Computer::new(Os::Macos).await;
    for (name, script) in &FX.script.tools {
        if !without.contains(&name.as_str()) {
            computer.put_tool(&format!("bin/{name}"), script);
        }
    }
    std::fs::remove_file(computer.path("bin/mv")).unwrap();
    computer.put_tool("installer", installer);
    computer
}

#[tokio::test]
async fn the_linux_script_sets_the_context_before_the_service_starts() {
    let computer = script_computer(&["apt-get"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert!(ended.status.success(), "{}", command::said(&ended));
    let seen = std::fs::read_to_string(computer.path("seen")).unwrap();
    assert_eq!(seen, FX.script.conf, "written before the installer ran");
    let calls = ran(&computer);
    let names: Vec<&str> = (calls.iter())
        .filter_map(|call| call.split(' ').next())
        .collect();
    // The installer notes itself as a tool, then says its `PATH`.
    let order = ["curl", "installer", "installer", "systemctl", "systemctl"];
    assert_eq!(names, order, "{calls:?}");
    assert!(calls[2].ends_with(":/usr/local/bin"), "{}", calls[2]);
    assert_eq!(calls[4], "systemctl restart ollama");
    let download = &FX.script.download;
    assert!(calls[0].starts_with(download.as_str()), "{}", calls[0]);
}

/// Each command gets what is left of one limit, and only one install runs at a time.
#[tokio::test]
async fn the_linux_script_bounds_all_it_runs_and_runs_alone() {
    let computer = script_computer(&["apt-get"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert!(ended.status.success(), "{}", command::said(&ended));
    let calls = computer.calls();
    assert_eq!(calls[0], "flock -n 9");
    let limit: u64 = FX.script.arguments[3].parse().unwrap();
    let grace = &FX.script.arguments[4];
    let limited: Vec<&String> = (calls.iter())
        .filter(|call| call.starts_with("timeout "))
        .collect();
    assert_eq!(limited.len(), 4, "{calls:?}");
    for call in limited {
        let words: Vec<&str> = call.split(' ').collect();
        assert_eq!(words[1..3], ["-k", grace], "{call}");
        let left: u64 = words[3].parse().unwrap();
        assert!((1..=limit).contains(&left), "{call}");
    }

    let locked = script_computer(&[], &FX.script.installer).await;
    locked.put_tool("bin/flock", "exit 1");
    let unlimited = script_computer(&["timeout"], &FX.script.installer).await;
    for (computer, says) in [(locked, "still running"), (unlimited, "timeout is missing")] {
        let ended = run_script(&computer).await;
        assert_eq!(ended.status.code(), Some(1));
        assert!(command::said(&ended).contains(says));
        assert_eq!(ran(&computer), [""; 0]);
    }
}

#[tokio::test]
async fn the_linux_script_installs_a_missing_zstd_first() {
    let computer = script_computer(&["zstd"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert!(ended.status.success(), "{}", command::said(&ended));
    let calls = ran(&computer);
    assert_eq!(calls[..2], ["apt-get update", "apt-get install -y zstd"]);

    let computer = script_computer(&["zstd", "apt-get"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert_eq!(ended.status.code(), Some(1));
    assert!(command::said(&ended).contains("zstd is missing"));
    assert_eq!(ran(&computer), [""; 0]);
}

/// `pkexec` ends with these codes itself when nothing ran.
#[tokio::test]
async fn a_failure_in_the_linux_script_is_no_refused_password() {
    for code in [126, 127] {
        let computer = script_computer(&[], &format!("exit {code}")).await;
        assert_eq!(run_script(&computer).await.status.code(), Some(1));
        assert!(!ran(&computer).iter().any(|c| c.contains("systemctl")));
    }
}
