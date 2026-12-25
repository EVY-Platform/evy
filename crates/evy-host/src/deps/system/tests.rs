use std::sync::atomic::Ordering;

use evy_test_support::environment;

use super::computer::{Computer, FX, PROGRAM, quick};
use super::spec::SCRIPTS;
use super::*;
use crate::config::Settings;
use crate::deps::installs::{Installs, Look};
use crate::store::Store;

const CONTEXT: &str = "OLLAMA_CONTEXT_LENGTH";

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
        let listed = computer.put_file("usr/local/bin/ollama");
        let on_path = computer.put_file("path/ollama");
        let named = computer.put_file("named/my-ollama");
        // A folder with the program's name is not the program.
        std::fs::create_dir_all(computer.path("folder/ollama")).unwrap();
        let search_path = ["missing", "folder", "path"].map(|dir| computer.path(dir));
        for (variable, found) in [(Some(named.clone()), &named), (None, &on_path)] {
            let tool = computer.tool_with(variable, search_path.to_vec(), quick());
            let settings = quick();
            let look = Installs::new("Ollama", Arc::new(tool), &settings)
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
    let program = computer.put_file(&FX.mac_app);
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
            // The script given to `pkexec`, which gets that address.
            Os::Linux => {
                assert_eq!(text, SCRIPTS[0].1);
                let [call] = &computer.calls()[..] else {
                    panic!("{:?}", computer.calls());
                };
                assert!(call.contains("/work/evy-install-ollama http"), "{call}");
                assert!(call.contains("/install.sh "), "{call}");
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
async fn an_ollama_evy_installs_serves_the_configured_context() {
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
                let set = at(&format!("launchctl setenv {CONTEXT} {}", FX.context));
                assert!(set.is_some() && set < at("open "), "{calls:?}");
            }
            Os::Linux => {
                let given = format!("ollama.service.d {CONTEXT}={}", FX.context);
                assert!(at(&given).is_some(), "{calls:?}");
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
        let error = failed(&computer.tool()).await;
        let script = computer.path("work/evy-install-ollama");
        let command = format!("sudo {} http", script.display());
        assert!(error.to_string().contains(&command), "{error}");
        assert!(
            error
                .to_string()
                .ends_with(&format!("{CONTEXT}={}", FX.context))
        );
        // It is still there for me to run.
        assert_eq!(std::fs::read_to_string(&script).unwrap(), SCRIPTS[0].1);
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

    // After a restart it is found like any other program, and is still EVY's.
    let found = located(&tool).await.unwrap();
    assert_eq!(found.source, Source::Found);
    assert_eq!(open().remember_program(found).unwrap(), installed);
    assert_eq!(open().installed_program("ollama").unwrap(), Some(installed));

    // One in another place is not.
    let other = computer.put_file("mine/ollama");
    let renamed = computer.tool_with(Some(other.clone()), Vec::new(), quick());
    let found = located(&renamed).await.unwrap();
    let saved = open().remember_program(found).unwrap();
    assert_eq!((saved.source, saved.program), (Source::Found, other));
    assert_eq!(saved.version, None, "the version was the other program's");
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
    ] {
        let edited = text.replace(from, to);
        assert_ne!(edited, text);
        let error = SystemSpec::parse(&edited).unwrap_err().to_string();
        assert!(error.contains(says), "{error}");
    }
}

/// `evy-install-ollama` with stand-ins for everything it would change on the computer.
async fn run_script(computer: &Computer) -> std::process::Output {
    let script = computer.put_file("evy-install-ollama");
    write_atomic_executable(&script, SCRIPTS[0].1.as_bytes()).unwrap();
    let bin = computer.path("bin");
    for name in &FX.script.borrowed {
        let real = std::env::split_paths(&environment::search_path())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap();
        std::os::unix::fs::symlink(real, bin.join(name)).unwrap();
    }
    let argv = [
        path_text(&script).unwrap(),
        "the installer",
        path_text(&computer.path("settings")).unwrap(),
        &format!("{CONTEXT}={}", FX.context),
    ]
    .map(str::to_owned);
    let env = [
        ("PATH".into(), bin.into_os_string()),
        ("INSTALLER".into(), "the installer".into()),
    ];
    let limit = quick().check_timeout;
    (command::output(&quick(), &argv, &computer.path(""), &env, limit).await).unwrap()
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
    let calls = computer.calls();
    let names: Vec<&str> = (calls.iter())
        .filter_map(|call| call.split(' ').next())
        .collect();
    // The installer notes itself as a tool, then says its `PATH`.
    let order = ["curl", "installer", "installer", "systemctl", "systemctl"];
    assert_eq!(names, order, "{calls:?}");
    assert!(calls[2].ends_with(":/usr/local/bin"), "{}", calls[2]);
    assert_eq!(calls[4], "systemctl restart ollama");
}

#[tokio::test]
async fn the_linux_script_installs_a_missing_zstd_first() {
    let computer = script_computer(&["zstd"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert!(ended.status.success(), "{}", command::said(&ended));
    let calls = computer.calls();
    assert_eq!(calls[..2], ["apt-get update", "apt-get install -y zstd"]);

    let computer = script_computer(&["zstd", "apt-get"], &FX.script.installer).await;
    let ended = run_script(&computer).await;
    assert_eq!(ended.status.code(), Some(1));
    assert!(command::said(&ended).contains("zstd is missing"));
    assert_eq!(computer.calls(), [""; 0]);
}

/// `pkexec` ends with these codes itself when nothing ran.
#[tokio::test]
async fn a_failure_in_the_linux_script_is_no_refused_password() {
    for code in [126, 127] {
        let computer = script_computer(&[], &format!("exit {code}")).await;
        assert_eq!(run_script(&computer).await.status.code(), Some(1));
        assert!(!computer.calls().iter().any(|c| c.contains("systemctl")));
    }
}
