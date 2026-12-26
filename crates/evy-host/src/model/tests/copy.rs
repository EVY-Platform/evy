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
        let fake = Arc::new(fake_with_model());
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
    host.run(context()).await;
    assert_eq!(host.made(), [(copy_name(), context())]);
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
