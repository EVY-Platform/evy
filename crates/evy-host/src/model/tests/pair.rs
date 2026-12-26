//! A change of the server and the model that are managed, and how a model is called before it.

use super::*;

const OTHER: &str = "other:1b";

/// A host in `dir` with the model `base` of the server at `origin`.
fn host_with(origin: OllamaOrigin, base: &str, dir: &Path) -> HostConfig {
    let mut config = HostConfig::new("host", dir, crate::runtime::browser::idle_target(dir));
    config.install_home = Some(dir.join("home"));
    let settings = Settings::clone(&config.settings);
    let model = (settings.model().clone()).with_pair(origin, base.to_owned());
    config.settings = Arc::new(settings.with_model(model));
    config
}

/// A server with EVY's default model and another, and its address.
async fn with_both() -> (Arc<Fake>, String) {
    let fake = fake_with_model();
    fake.tags.lock().unwrap().push(OTHER.to_owned());
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    (fake, endpoint)
}

async fn ready(m: &OllamaManager) -> ModelStatus {
    wait_for(m, "Ready", |s| s.state == ModelState::Ready).await
}

fn count(bodies: &Mutex<Vec<Value>>) -> usize {
    bodies.lock().unwrap().len()
}

#[tokio::test]
async fn nothing_is_created_or_downloaded_on_another_computer() {
    let tmp = tempfile::tempdir().unwrap();
    let (here, endpoint) = with_both().await;
    let m = Arc::new(manager(
        test_config(&endpoint, tmp.path()),
        tmp.path(),
        None,
    ));
    m.start(LogSink::discard());
    ready(&m).await;
    assert_eq!(count(&here.create_bodies), 1);
    let mut before = m.status();

    let (there, endpoint) = with_both().await;
    let elsewhere = OllamaOrigin::external_for_tests(origin(&endpoint).url().clone());
    let config = host_with(elsewhere, OTHER, tmp.path());
    let called = m.callable(config.settings.model()).await;
    assert_eq!(called, Ok(OTHER.to_owned()));
    assert!(there.version_calls.lock().unwrap().is_empty());

    m.rebind(&config).unwrap();
    let status = ready(&m).await;
    assert_eq!((&*status.model, &*status.endpoint), (OTHER, &*endpoint));
    assert!(!status.local);
    assert!(m.clone().repairs().is_none());
    assert_eq!(
        (count(&there.create_bodies), count(&there.pull_bodies)),
        (0, 0)
    );

    // What managed the one before is gone, and said nothing of it as the new one's.
    let gone = async { while before.changed().await.is_ok() {} };
    tokio::time::timeout(TIMING.timeout(), gone).await.unwrap();
    assert_eq!(count(&here.create_bodies), 1);
    m.shutdown().await;
}

#[tokio::test]
async fn a_model_of_this_computer_is_checked_as_the_copy_it_will_be_called_by() {
    let tmp = tempfile::tempdir().unwrap();
    let (here, endpoint) = with_both().await;
    let m = manager(test_config(&endpoint, tmp.path()), tmp.path(), None);
    m.start(LogSink::discard());
    let before = ready(&m).await;

    let config = host_with(origin(&endpoint), OTHER, tmp.path());
    let called = m.callable(config.settings.model()).await.unwrap();
    assert_ne!(called, OTHER);
    {
        let made = here.create_bodies.lock().unwrap();
        let context = config.settings.model().ollama_context();
        assert_eq!(made.len(), 2);
        assert_eq!(
            (&made[1]["model"], &made[1]["from"]),
            (&json!(called), &json!(OTHER))
        );
        assert_eq!(made[1]["parameters"]["num_ctx"], context);
    }
    assert_eq!(
        m.status().borrow().model,
        before.model,
        "it is not used yet"
    );

    m.rebind(&config).unwrap();
    assert_eq!(ready(&m).await.model, called);
    assert_eq!(
        (count(&here.create_bodies), count(&here.pull_bodies)),
        (2, 0)
    );

    // One that is not there is not downloaded, and a server that is not there is not started.
    let absent = host_with(origin(&endpoint), &FX.real.absent_model, tmp.path());
    let missing = m.callable(absent.settings.model()).await.unwrap_err();
    assert!(
        matches!(missing, ModelFailure::ModelMissing { .. }),
        "{missing:?}"
    );
    let silent = endpoint_at(&FX.fake_ollama.endpoint, dead_addr());
    let nowhere = host_with(origin(&silent), OTHER, tmp.path());
    let failed = m.callable(nowhere.settings.model()).await;
    assert_eq!(failed, Err(ModelFailure::silent(&silent)));
    assert_eq!(count(&here.pull_bodies), 0);
    m.shutdown().await;
}
