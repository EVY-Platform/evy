use evy_test_support::timing::TIMING;
use tokio::sync::oneshot;

use super::*;

/// A session ends while the store works for it: its peer left, or a newer connection took its place.
#[tokio::test]
async fn a_store_failure_is_told_when_the_session_that_met_it_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("evy.db");
    let store = Store::open(&path, &Settings::defaults().engine().store).unwrap();
    let key = SecretKey::generate();
    let sync = SyncService::start(
        key,
        Arc::new(store),
        SyncConfig::disabled(),
        LogSink::discard(),
    );
    let sync = sync.await.unwrap();
    let (failures, mut told) = mpsc::unbounded_channel();
    sync.report_to(failures);
    let (started, begun) = oneshot::channel();
    let (go, held) = std::sync::mpsc::channel::<()>();
    let shared = sync.shared.clone();
    let session = tokio::spawn(async move {
        let work = move |_: &Store| -> Result<()> {
            started.send(()).unwrap();
            held.recv()?;
            Err(rusqlite::Error::InvalidQuery.into())
        };
        shared.blocking(work).await
    });
    begun.await.unwrap();
    session.abort();
    assert!(session.await.unwrap_err().is_cancelled());

    go.send(()).unwrap();
    let failure = tokio::time::timeout(TIMING.timeout(), told.recv()).await;
    let failure = failure.expect("no failure in time").unwrap();
    assert_eq!(failure.part, StartPart::ChatStore);
    assert_eq!(failure.path, Some(path));
}
