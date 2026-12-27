use evy_test_support::timing::TIMING;

use super::*;
use crate::config::Settings;
use crate::process_group::tests::{ROUNDS, chain, started};

fn shell(script: &str) -> Vec<String> {
    ["/bin/sh", "-c", script].map(str::to_owned).to_vec()
}

fn keeping(output_max_bytes: usize) -> InstallSettings {
    InstallSettings {
        output_max_bytes,
        ..*Settings::defaults().install()
    }
}

fn environment() -> Vec<(OsString, OsString)> {
    vec![("PATH".into(), "/usr/bin:/bin".into())]
}

/// Writes its process id to `pid`, and leaves a child waiting that has let go of the output.
const LEAVES_A_CHILD: &str = "mkfifo go; (read -r line < go) > /dev/null 2>&1 & \
                              echo $$ > pid.new; mv pid.new pid; read -r line < go";

#[tokio::test]
async fn a_dropped_command_has_ended_with_all_it_started_when_the_drop_returns() {
    let settings = keeping(1000);
    let (argv, env) = (shell(LEAVES_A_CHILD), environment());
    for reads_a_line in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let cwd = folder.path();
        let command = async {
            if reads_a_line {
                let line = printed_line(&settings, &argv, cwd, &env, |line| Some(line)).await;
                line.map(drop)
            } else {
                run(&settings, &argv, cwd, &env).await
            }
        };
        let group = tokio::select! {
            ended = command => panic!("{ended:?}"),
            group = started(cwd) => group,
        };
        assert!(!group_alive(group), "it still runs");
    }
}

#[tokio::test]
async fn a_command_past_its_limit_has_ended_with_all_it_started() {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = keeping(1000);
    settings.step_timeout = TIMING.poll() * 50;
    let argv = shell(LEAVES_A_CHILD);
    let ended = run(&settings, &argv, folder.path(), &environment()).await;
    let error = ended.unwrap_err().to_string();
    assert!(error.contains("took longer than"), "{error}");
    assert!(!group_alive(started(folder.path()).await), "it still runs");
}

#[tokio::test]
async fn a_process_that_starts_as_its_command_is_ended_ends_too() {
    let mut settings = keeping(1000);
    let env = environment();
    for _ in 0..ROUNDS {
        let (folder, script) = chain();
        let argv = shell(&script);
        let group = tokio::select! {
            ended = run(&settings, &argv, folder.path(), &env) => panic!("{ended:?}"),
            group = started(folder.path()) => group,
        };
        assert!(!group_alive(group), "it still runs after a drop");
    }
    settings.step_timeout = TIMING.poll() * 10;
    for _ in 0..ROUNDS {
        let (folder, script) = chain();
        let ended = run(&settings, &shell(&script), folder.path(), &env).await;
        let error = format!("{:#}", ended.unwrap_err());
        assert!(!error.contains("still runs"), "{error}");
        assert!(!group_alive(started(folder.path()).await), "{error}");
    }
}

#[tokio::test]
async fn only_the_end_of_what_a_command_prints_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let kept = 64;
    let settings = keeping(kept);
    let script = "i=0; while [ $i -lt 500 ]; do echo line $i; echo error $i >&2; i=$((i+1)); done";
    let limit = settings.check_timeout;
    let argv = shell(script);
    let ended = output(&settings, &argv, folder.path(), &environment(), limit).await;
    let ended = ended.unwrap();
    assert_eq!((ended.stdout.len(), ended.stderr.len()), (kept, kept));
    assert!(ended.stdout.ends_with(b"line 499\n"));
    assert!(ended.stderr.ends_with(b"error 499\n"));

    // A line is found however much comes before it, and one that never ends is an error.
    let env = environment();
    let last = |line: &'static str| {
        let (settings, env, argv) = (&settings, &env, shell(line));
        let cwd = folder.path();
        async move { printed_line(settings, &argv, cwd, env, |line| line.strip_prefix("last ")).await }
    };
    let found = last("i=0; while [ $i -lt 500 ]; do echo line $i; i=$((i+1)); done; echo last one");
    assert_eq!(found.await.unwrap(), "one");
    let endless = last("while :; do printf 'no end '; done").await;
    let error = format!("{:#}", endless.unwrap_err());
    assert!(error.contains("a line of more than 64 bytes"), "{error}");
}

#[tokio::test]
async fn the_steps_a_command_tells_are_shown_as_they_come() {
    let folder = tempfile::tempdir().unwrap();
    let (progress, mut steps) = ProgressSink::channel();
    let mut told = Told::new("> ", &progress);
    let script = "echo '> Checking out main (attempt 1 of 2)'; echo a detail; echo '>'; \
                  mkfifo go; printf '> Installing '; echo dependencies; read -r line < go; exit 3";
    let argv = shell(script);
    let (settings, env) = (keeping(1000), environment());
    let command = run_told(&settings, &argv, folder.path(), &env, &mut told);
    let reads = async {
        assert_eq!(steps.recv().await.unwrap(), "checking out main");
        assert_eq!(steps.recv().await.unwrap(), "installing dependencies");
        std::fs::write(folder.path().join("go"), "\n").unwrap();
    };
    let (ended, ()) = tokio::join!(command, reads);
    ended.unwrap_err();
    assert_eq!(told.last().unwrap(), "installing dependencies");
    assert_eq!(steps.try_recv().ok(), None);
}
