//! The program that scores each step: one that hangs is ended, and never are there two.

use std::process::Stdio;

use evy_host::engine::classifier_script::{Script, Start, Started};
use rustix::process::{Pid, test_kill_process};
use tokio::io::{AsyncBufReadExt as _, BufReader};

use super::*;

/// The real program, whose starts go as a script says.
pub(crate) struct Hanging(pub(crate) tempfile::TempDir);

impl Hanging {
    pub(crate) fn new(starts: &[Start]) -> Hanging {
        let folder = tempfile::tempdir().unwrap();
        Script::install(folder.path(), &real_library(), starts).unwrap();
        Hanging(folder)
    }

    /// A host that ends the program when it takes longer than `start` or `score`. A limit that a working
    /// program has to keep is a long one, so that a computer that stalls does not end it.
    pub(crate) fn opts(&self, start: Duration, score: Duration) -> Opts {
        Opts {
            classifier: TestClassifier::Packaged(self.0.path().to_owned()),
            settings: Some(settings::unhurried(|_| {}).with_classifier_limits(start, score)),
            ..Opts::default()
        }
    }

    /// Every start of the program: each found the one before it over.
    pub(crate) fn started(&self) -> Vec<u32> {
        let started: Vec<Started> = Script::started(self.0.path()).unwrap();
        for one in &started {
            assert_eq!(one.beside, Vec::<u32>::new(), "{started:?}");
        }
        started.iter().map(|one| one.pid).collect()
    }

    /// None of them runs any more.
    pub(crate) async fn all_ended(&self) {
        let pids = self.started();
        let over = |pid: &u32| {
            let pid = Pid::from_raw(i32::try_from(*pid).unwrap()).unwrap();
            test_kill_process(pid).is_err()
        };
        wait_until("every program to end", || pids.iter().all(over)).await;
    }
}

#[tokio::test]
async fn a_classifier_that_hangs_is_ended_and_started_again() {
    let program = Hanging::new(&[Start::HangsLater, Start::Works]);
    let opts = program.opts(TIMING.timeout(), TIMING.short_timeout());
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("write", call("workspace_write")).await;
    assert_eq!(program.started().len(), 2);
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    program.all_ended().await;
}

#[tokio::test]
async fn a_classifier_that_hangs_twice_refuses_the_step() {
    let program = Hanging::new(&[Start::HangsLater, Start::HangsScoring]);
    let opts = program.opts(TIMING.timeout(), TIMING.short_timeout());
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let refused = hook.ask("write", call("workspace_write"));
    host.paused_unchecked(&fixture, &chat, vec![refused], next)
        .await;
    // The last one is the check of the fix.
    assert_eq!(program.started().len(), 3);
    program.all_ended().await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_classifier_that_hangs_while_starting_is_ended() {
    let program = Hanging::new(&[Start::HangsStarting]);
    let fixture = HostFixture::new();
    let opts = program.opts(TIMING.settle(), TIMING.timeout());
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let snap = host
        .wait_snap("the classifier failed", |s| {
            matches!(s.classifier, ClassifierStatus::Failed(_))
        })
        .await;
    let ClassifierStatus::Failed(why) = snap.classifier else {
        unreachable!()
    };
    assert!(why.contains("not ready within"), "{why}");
    program.all_ended().await;
    host.shutdown().await;
}

/// Steps asked for at the same moment wait for the one program, and for the one that replaces it.
#[tokio::test]
async fn never_two_classifier_programs_at_once() {
    let program = Hanging::new(&[Start::HangsLater, Start::Works]);
    let opts = program.opts(TIMING.timeout(), TIMING.short_timeout());
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let steps = ["first", "second", "third"].map(|id| hook.ask(id, call("workspace_read")));
    for step in steps {
        let reply = step.await.unwrap().unwrap();
        assert!(allowed(&reply), "{reply}");
    }
    assert_eq!(program.started().len(), 2);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    program.all_ended().await;
}

/// EVY closes the program's input when it ends, also when it is killed.
#[tokio::test]
async fn a_program_ends_with_its_input() {
    let library = real_library().join(Script::library_file().unwrap());
    let mut program = tokio::process::Command::new(env!("CARGO_BIN_EXE_evy-classifier"))
        .arg(library)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut said = BufReader::new(program.stdout.take().unwrap()).lines();
    let ready = timeout(TIMING.timeout(), said.next_line()).await;
    let ready = ready.expect("ready in time").unwrap().unwrap();
    assert!(ready.starts_with(r#"{"ready""#), "{ready}");
    drop(program.stdin.take());
    let ended = timeout(TIMING.timeout(), program.wait()).await;
    assert!(ended.expect("it still runs").unwrap().success());
}
