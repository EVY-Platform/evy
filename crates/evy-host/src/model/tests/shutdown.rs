//! What stopping the manager ends, and what it reports.

use super::*;

#[tokio::test]
async fn shutdown_stops_polling() {
    let fake = Arc::new(fake_with_model());
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = manager(test_config(&endpoint, tmp.path()), tmp.path(), Vec::new());
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    let calls = || fake.ps_calls.load(Ordering::SeqCst);
    waits::until("a poll", TIMING.timeout(), || calls() >= 1).await;
    m.shutdown().await;
    let made = calls();
    waits::never("a poll after the stop", || calls() != made).await;
    m.shutdown().await; // idempotent
}

#[tokio::test]
#[should_panic(expected = "the worker broke")]
async fn a_worker_that_panicked_fails_the_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let m = manager(
        test_config(&FX.fake_ollama.external_endpoint, tmp.path()),
        tmp.path(),
        Vec::new(),
    );
    let worker = tokio::spawn(async { panic!("the worker broke") });
    waits::until("the panic", TIMING.timeout(), || worker.is_finished()).await;
    *m.task.lock().unwrap() = Some(worker);
    m.shutdown().await;
}
