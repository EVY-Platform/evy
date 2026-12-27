//! EVY's own copy of the model: what it is made from, and what it is never made over.

use super::installs::store;
use super::*;
use crate::model::copy::last_name;

struct Host {
    fake: Arc<Fake>,
    endpoint: String,
    folder: tempfile::TempDir,
}

impl Host {
    /// An Ollama that has the packaged model and `others`.
    async fn with(others: &[&str]) -> Host {
        let fake = Arc::new(Fake {
            pull_lines: FX.pulls.external.clone(),
            ..fake_with_model()
        });
        let others = others.iter().map(|name| (*name).to_owned());
        fake.tags.lock().unwrap().extend(others);
        Host {
            endpoint: serve(fake.clone()).await,
            fake,
            folder: tempfile::tempdir().unwrap(),
        }
    }

    /// Starts EVY, waits until the model is ready and stops it. Returns the name that is called.
    async fn run(&self, context: u64) -> String {
        let dir = self.folder.path();
        let mut config = test_config(&self.endpoint, dir);
        config.context_length = context;
        let m = manager(config, dir, None);
        m.start(LogSink::discard());
        let status = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        m.shutdown().await;
        status.model
    }

    /// Starts EVY and has it bring its model back, once.
    async fn repair(&self) {
        let dir = self.folder.path();
        let m = manager(test_config(&self.endpoint, dir), dir, None);
        m.start(LogSink::discard());
        m.download(&ProgressSink::discard()).await.unwrap();
        wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        m.shutdown().await;
    }

    /// The names of the models made since the last call, each with its context.
    fn made(&self) -> Vec<(String, u64)> {
        let bodies = std::mem::take(&mut *self.fake.create_bodies.lock().unwrap());
        let made = |body: Value| {
            assert_eq!(body["from"], model_name());
            let name = body["model"].as_str().unwrap().to_owned();
            (name, body["parameters"]["num_ctx"].as_u64().unwrap())
        };
        // A digest names the number of the creation: what was taken is not counted again.
        bodies.into_iter().map(made).collect()
    }

    fn change(&self, model: &str, digest: &str) {
        let mut digests = self.fake.digests.lock().unwrap();
        digests.insert(model.to_owned(), digest.to_owned());
    }
}

fn context() -> u64 {
    defaults().model().ollama_context()
}

fn second_name() -> String {
    format!("evy-2-{}", model_name())
}

#[tokio::test]
async fn the_copy_is_created_from_the_base_with_the_context() {
    let host = Host::with(&[]).await;
    assert_eq!(host.run(context()).await, copy_name());
    let body = json!({
        "model": format!("evy-{}", model_name()),
        "from": model_name(),
        "parameters": { "num_ctx": 65536 },
        "stream": false,
    });
    assert_eq!(*host.fake.create_bodies.lock().unwrap(), [body]);
    assert!(host.fake.pull_bodies.lock().unwrap().is_empty());
    // The next start finds it as it must be.
    assert_eq!(host.run(context()).await, copy_name());
    assert_eq!(host.made(), [(copy_name(), context())]);
}

#[tokio::test]
async fn a_copy_with_another_context_is_made_again() {
    let host = Host::with(&[]).await;
    host.run(context()).await;
    host.made();
    assert_eq!(host.run(context() * 2).await, copy_name());
    assert_eq!(host.made(), [(copy_name(), context() * 2)]);
    // So is one whose model was updated, and one that is gone.
    host.change(&model_name(), "updated");
    host.run(context() * 2).await;
    assert_eq!(host.made(), [(copy_name(), context() * 2)]);
    host.fake
        .tags
        .lock()
        .unwrap()
        .retain(|name| *name != copy_name());
    host.run(context()).await;
    assert_eq!(host.made(), [(copy_name(), context())]);
}

#[tokio::test]
async fn a_model_with_evys_prefix_and_no_record_is_mine_and_a_vacant_name_is_used() {
    let host = Host::with(&[&copy_name()]).await;
    assert_eq!(host.run(context()).await, second_name());
    assert_eq!(host.made(), [(second_name(), context())]);
    // The next start calls that one from the first, also when the first name is free by then.
    let saved = store(host.folder.path());
    let last = last_name(&saved, &model_name()).unwrap();
    assert_eq!(last.as_deref(), Some(&*second_name()));
    host.fake
        .tags
        .lock()
        .unwrap()
        .retain(|name| *name != copy_name());
    assert_eq!(host.run(context()).await, second_name());
    assert_eq!(host.made(), []);
}

#[tokio::test]
async fn a_model_of_mine_is_never_created_over_or_removed() {
    let host = Host::with(&["mine"]).await;
    host.run(context()).await;
    host.made();
    // I made one of my own under the name of EVY's copy.
    host.change(&copy_name(), "mine too");
    assert_eq!(host.run(context() * 2).await, second_name());
    assert_eq!(host.made(), [(second_name(), context() * 2)]);
    let there = host.fake.tags.lock().unwrap().clone();
    assert_eq!(
        there,
        [model_name(), "mine".into(), copy_name(), second_name()]
    );
    let digests = host.fake.digests.lock().unwrap();
    assert_eq!(digests[&copy_name()], "mine too");
}

/// A model that EVY finds, or that I downloaded over the one EVY had, is mine.
#[tokio::test]
async fn a_base_that_was_there_is_not_downloaded_again() {
    let host = Host::with(&[]).await;
    host.run(context()).await;
    host.made();
    host.repair().await;
    assert!(host.fake.pull_bodies.lock().unwrap().is_empty());
    assert_eq!(host.made(), [(copy_name(), context())], "EVY's own is");
}

#[tokio::test]
async fn a_base_that_changed_since_evy_downloaded_it_is_not_downloaded_again() {
    let host = Host::with(&[]).await;
    host.fake.tags.lock().unwrap().clear();
    let pulls = || host.fake.pull_bodies.lock().unwrap().len();
    host.repair().await;
    assert_eq!(pulls(), 1);
    // The next one still knows that EVY downloaded it.
    host.repair().await;
    assert_eq!(pulls(), 2);
    host.change(&model_name(), "updated");
    host.made();
    host.repair().await;
    assert_eq!(pulls(), 2);
    assert_eq!(host.made(), [(copy_name(), context())]);
}

/// Its program is there, and it answers: whatever EVY does for its model, EVY starts none beside it.
#[tokio::test]
async fn a_found_ollama_gets_no_setting_and_no_restart() {
    let host = Host::with(&["mine"]).await;
    let dir = host.folder.path();
    let program = fake_binary(dir, &FX.serve.tails.long);
    let m = manager(test_config(&host.endpoint, dir), dir, Some(program));
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    let nobody = ProgressSink::discard();
    m.download(&nobody).await.unwrap();
    m.start_server(&nobody).await.unwrap();
    m.install_server(&nobody).await.unwrap();
    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(!s.managed);
    m.shutdown().await;
    assert!(!dir.join(&FX.serve.spawned).exists());
    let computer = dir.join("computer");
    assert!(!computer.exists(), "nothing is written for its service");
    let there = host.fake.tags.lock().unwrap().clone();
    assert_eq!(there, [model_name(), "mine".into(), copy_name()]);
}
