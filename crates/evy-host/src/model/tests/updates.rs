//! What the manager does while its server's program is updated.

use super::*;
use crate::process_group::{Signalled, group_alive, signal_group};
use rustix::process::Signal;

/// The process id of the last server that was started in `dir`.
fn server(dir: &Path) -> u32 {
    let spawned = std::fs::read_to_string(dir.join(&FX.serve.spawned)).unwrap();
    let pid = spawned.lines().find_map(|line| line.strip_prefix("pid="));
    pid.unwrap().parse().unwrap()
}

async fn ready(m: &OllamaManager) -> ModelStatus {
    wait_for(m, "Ready", |s| s.state == ModelState::Ready).await
}

#[tokio::test]
async fn a_server_is_ended_for_an_update_and_started_again_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let program = fake_binary(tmp.path(), &FX.serve.tails.long);
    let marker = tmp.path().join(&FX.serve.spawned);
    let fake = Fake {
        up_marker: Some(marker.clone()),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(Arc::new(fake)).await;
    let start = || {
        let m = manager(test_config(&endpoint, tmp.path()), tmp.path(), None);
        m.start(LogSink::discard());
        m
    };
    let mut m = start();
    // Its own server, and then one that an earlier host left running.
    for managed in [true, false] {
        assert_eq!(ready(&m).await.managed, managed);
        let pid = server(tmp.path());
        m.pause(String::new()).await;
        m.show_update("moving it".to_owned());
        let step = "moving it".to_owned();
        assert_eq!(m.status().borrow().state, ModelState::Updating { step });
        assert_eq!(m.status().borrow().version, None);
        assert!(group_alive(pid), "only an update that begins ends it");

        m.end_servers(&program).await.unwrap();
        assert!(!group_alive(pid));
        std::fs::remove_file(&marker).unwrap();
        m.resume();
        m.resume();
        let again = ready(&m).await;
        assert!(again.managed, "this host started it");
        assert!(again.version.is_some());
        assert_ne!(server(tmp.path()), pid);
        m.shutdown().await;
        m = start();
    }
    m.shutdown().await;
    m.end_servers(&program).await.unwrap();
}

/// The settings of the runtime I chose were refused, so nothing was started yet.
#[tokio::test]
async fn an_update_starts_no_server_that_was_not_managed_before() {
    let tmp = tempfile::tempdir().unwrap();
    let remote = &FX.fake_ollama.external_endpoint;
    let m = manager(test_config(remote, tmp.path()), tmp.path(), None);
    m.pause(String::new()).await;
    m.resume();
    assert!(m.task.lock().unwrap().is_none());
}

#[tokio::test]
async fn a_server_of_another_program_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let theirs = tmp.path().join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    let args = [FX.serve.args.clone()];
    let mut command = tokio::process::Command::new(fake_binary(&theirs, &FX.serve.tails.long));
    command.args(&args).kill_on_drop(true);
    new_session(&mut command);
    let mut child = command.spawn().unwrap();
    let theirs_pid = child.id().unwrap();
    waits::until("their server", TIMING.timeout(), || {
        theirs.join(&FX.serve.spawned).exists()
    })
    .await;
    let own = fake_binary(tmp.path(), &FX.serve.tails.long);
    assert_eq!(servers::running_from(&own, &args).unwrap(), [0; 0]);
    let running = servers::running_from(&theirs.join(&FX.serve.binary), &args);
    assert_eq!(running.unwrap(), [theirs_pid]);
    // What their server started holds its output open after it: the whole group ends.
    assert_eq!(signal_group(theirs_pid, Signal::KILL), Signalled::Sent);
    child.wait().await.unwrap();
}
