//! Updates of Ollama, whose files may be an administrator's and whose server runs by itself.

use super::*;
use crate::deps::provider::{
    AfterFailure, FailedUpdate, Maintained, Servers, UpdateProgress, UpdateWay,
};

const APP: &str = "Applications/Ollama.app";
const OLD: &str = "0.40.1";

/// The owner's Ollama, which says nothing of its version until its server runs.
async fn theirs(tool: &SystemTool, version: Option<&str>) -> Resolved {
    let found = located(tool).await.unwrap();
    assert_eq!(found.source, Source::Found);
    Resolved {
        version: version.map(str::to_owned),
        ..found
    }
}

async fn update(tool: &SystemTool, current: &Resolved) -> Result<Resolved, FailedUpdate> {
    tool.update(current, &[], &UpdateProgress::discard()).await
}

fn asked_for_a_password(computer: &Computer) -> usize {
    let asks = |call: &&String| call.starts_with("osascript ") || call.starts_with("pkexec ");
    computer.calls().iter().filter(asks).count()
}

/// The command the app links into `/usr/local/bin` leads to it.
#[tokio::test]
async fn the_owners_app_is_replaced_and_its_server_started_again() {
    let computer = Computer::new(Os::Macos).await;
    let program = computer.put_program(&FX.mac_app);
    let command = computer.path("usr/local/bin/ollama");
    std::fs::create_dir_all(command.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&program, &command).unwrap();
    let on_path = vec![computer.path("usr/local/bin")];
    let tool = computer.tool_with(None, on_path, quick());
    let current = theirs(&tool, Some(OLD)).await;
    assert_eq!(current.program, command);
    let way = UpdateWay::Official(Some(Servers::EndBefore));
    assert_eq!(tool.update_way(&current).unwrap(), way);

    let updated = update(&tool, &current).await.unwrap();
    assert_eq!(updated.version.as_ref(), Some(&FX.version));
    assert_eq!((updated.program, updated.source), (command, Source::Found));
    assert_eq!(std::fs::read_to_string(&program).unwrap(), PROGRAM);
    let calls = computer.calls();
    let names: Vec<&str> = (calls.iter())
        .filter_map(|call| call.split(' ').next())
        .collect();
    // The owner's settings of the session stay as they are.
    assert_eq!(names, ["ditto", "codesign", "ollama"], "{calls:?}");
    let apps = std::fs::read_dir(computer.path("Applications")).unwrap();
    assert_eq!(apps.count(), 1, "nothing is left beside it");
}

/// The server answers with the version that was there, so the new one is none.
#[tokio::test]
async fn an_app_that_does_not_bring_a_newer_server_is_put_back() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool(&FX.mac_app, "touch '{root}/up'");
    let program = computer.path(&FX.mac_app);
    let before = std::fs::read(&program).unwrap();
    let tool = computer.tool();
    let current = theirs(&tool, Some(&FX.version)).await;
    let failed = update(&tool, &current).await.unwrap_err();
    assert!(matches!(failed.after, AfterFailure::WentBack), "{failed:?}");
    assert_eq!(std::fs::read(&program).unwrap(), before);
    let calls = computer.calls();
    let started = calls.iter().filter(|call| call.starts_with("ollama serve"));
    assert_eq!(started.count(), 2, "{calls:?}");
}

#[tokio::test]
async fn a_download_nobody_of_ollamas_signed_replaces_no_app() {
    let computer = Computer::new(Os::Macos).await;
    computer.put_tool("usr/bin/codesign", &FX.signature["refused"]);
    let program = computer.put_program(&FX.mac_app);
    let tool = computer.tool();
    let failed = update(&tool, &theirs(&tool, None).await).await.unwrap_err();
    assert!(
        matches!(failed.after, AfterFailure::Unchanged),
        "{failed:?}"
    );
    assert_eq!(std::fs::read(&program).unwrap(), b"");
    assert!(!computer.path("work").exists());
}

#[tokio::test]
async fn a_closed_password_prompt_changes_nothing_and_is_not_shown_again() {
    let linux = Computer::new(Os::Linux).await;
    linux.put_tool("usr/bin/pkexec", &FX.pkexec["closed"]);
    linux.put_program("usr/local/bin/ollama");
    linux.put_program("usr/local/lib/ollama/library");
    let mac = Computer::new(Os::Macos).await;
    mac.put_program(&FX.mac_app);
    mac.restrict_applications();
    mac.put_tool("usr/bin/osascript", &FX.osascript["closed"]);
    for computer in [linux, mac] {
        let tool = computer.tool();
        let current = theirs(&tool, Some(OLD)).await;
        let failed = update(&tool, &current).await.unwrap_err();
        assert_eq!(refusal(&failed.error), &Refused::Closed);
        let told =
            "Ollama could not be updated: the password prompt was closed. Nothing was changed.";
        assert_eq!(failed.message("Ollama"), told);
        assert_eq!(asked_for_a_password(&computer), 1);
        located(&tool).await.unwrap();
        assert_eq!(asked_for_a_password(&computer), 1);
    }
}

/// The files are root's, so the version that was there is installed again.
#[tokio::test]
async fn a_linux_service_goes_back_by_its_version() {
    let computer = Computer::new(Os::Linux).await;
    computer.put_program("usr/local/bin/ollama");
    let tool = computer.tool();
    let current = theirs(&tool, None).await;
    let way = tool.update_way(&current).unwrap();
    assert!(
        matches!(way, UpdateWay::NotByEvy(_)),
        "a program alone is not what the installer leaves"
    );
    computer.put_program("usr/local/lib/ollama/library");
    let failed = update(&tool, &current).await.unwrap_err();
    assert!(failed.error.to_string().contains("which version"));
    assert_eq!(asked_for_a_password(&computer), 0);

    let current = theirs(&tool, Some(&FX.version)).await;
    let failed = update(&tool, &current).await.unwrap_err();
    assert!(matches!(failed.after, AfterFailure::WentBack), "{failed:?}");
    let calls = computer.calls();
    let given: Vec<&String> = (calls.iter())
        .filter(|call| call.contains(" evy-install-ollama http"))
        .collect();
    assert_eq!(given.len(), 2, "{calls:?}");
    for (call, version) in given.iter().zip(["", &FX.version]) {
        // No settings folder is given, so what the owner set for the service stays.
        assert!(call.contains("/install.sh  /run/"), "{call}");
        assert!(call.contains(&format!(" 300 {version} OLLAMA_")), "{call}");
    }
}

/// What the owner set for the service is not EVY's to change in an update.
#[tokio::test]
async fn the_linux_script_installs_a_version_and_leaves_the_settings() {
    let installer = "echo \"version $OLLAMA_VERSION\" >> '{root}/calls'";
    let computer = script_computer(&["apt-get"], installer).await;
    let mut arguments = FX.script.arguments.clone();
    arguments[1].clear();
    OLD.clone_into(&mut arguments[7]);
    let ended = run_script_with(&computer, arguments).await;
    assert!(ended.status.success(), "{}", command::said(&ended));
    assert!(ran(&computer).contains(&format!("version {OLD}")));
    assert!(!computer.path("settings").exists());
}

/// The packaged script `name` in the shell it is written for, with `arguments`.
async fn run_packaged(name: &str, arguments: &[&str]) -> Result<()> {
    let script = packaged_script(&format!("config/install/{name}.sh")).unwrap();
    let shell = script.lines().next().unwrap().strip_prefix("#!").unwrap();
    let argv: Vec<String> = ([shell, "-c", script, name].iter())
        .chain(arguments)
        .map(|word| (*word).to_owned())
        .collect();
    let env = [("PATH".into(), environment::search_path())];
    command::run(&quick(), &argv, &std::env::temp_dir(), &env).await
}

#[tokio::test]
async fn an_app_that_cannot_be_copied_leaves_the_one_that_was_there() {
    let computer = Computer::new(Os::Macos).await;
    let program = computer.put_program(&FX.mac_app);
    let app = computer.path(APP);
    let (missing, app) = (computer.path("missing"), path_text(&app).unwrap());
    let copied = run_packaged("evy-replace-app", &[path_text(&missing).unwrap(), app]).await;
    copied.unwrap_err();
    assert!(program.exists());
    let apps = std::fs::read_dir(computer.path("Applications")).unwrap();
    assert_eq!(apps.count(), 1);
}

#[tokio::test]
async fn only_what_runs_from_the_app_is_stopped() {
    let computer = Computer::new(Os::Macos).await;
    let start = |path: &str| {
        let program = computer.path(path);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        // It waits for a line that never comes.
        (tokio::process::Command::new(program).args(["-c", "read line"]))
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let mut server = start(&FX.mac_app);
    // Waiting for it would close this, and so end it.
    let _input = server.stdin.take();
    let mut other = start("Applications/Other.app/Contents/Resources/ollama");
    let app = computer.path(APP);
    let arguments = [path_text(&app).unwrap(), "30"];
    let stopped = run_packaged("evy-stop-app", &arguments);
    // It waits until the process is gone, and a child is only once it is waited for.
    let (stopped, ended) = tokio::join!(stopped, server.wait());
    stopped.unwrap();
    let signal = std::os::unix::process::ExitStatusExt::signal(&ended.unwrap());
    assert_eq!(signal, Some(rustix::process::Signal::TERM.as_raw()));
    assert_eq!(other.try_wait().unwrap(), None);
}

/// Ollama's app would ask for a password before its server runs, so EVY runs the server without it.
#[tokio::test]
async fn a_started_server_outlives_its_step_in_a_group_of_its_own() {
    let computer = Computer::new(Os::Macos).await;
    let program = computer.path("server");
    // It says who it is, then waits to be ended.
    computer.put_tool(
        "server",
        r#"echo "$$ $1 $OLLAMA_HOST"; read line < "$0.never""#,
    );
    let never = computer.path("server.never");
    let made = std::process::Command::new("mkfifo").arg(&never).status();
    assert!(made.unwrap().success());
    let log = computer.path("data/logs/ollama.log");
    let address = format!("{HOST}={}", FX.host);
    let paths = [&program, &log].map(|path| path_text(path).unwrap());
    let arguments = [paths[0], paths[1], &address, "serve"];
    let started = run_packaged("evy-start-server", &arguments).await;
    started.unwrap();
    // Opening the other end waits until the server got there, so its line is in the log by then.
    let input = tokio::task::spawn_blocking(move || std::fs::File::create(never).unwrap());
    let input = input.await.unwrap();
    let said = std::fs::read_to_string(&log).unwrap();
    let (pid, rest) = said.trim_end().split_once(' ').unwrap();
    assert_eq!(rest, format!("serve {}", FX.host));
    assert!(crate::runtime::process::leads_group(pid.parse().unwrap()));
    drop(input);
}
