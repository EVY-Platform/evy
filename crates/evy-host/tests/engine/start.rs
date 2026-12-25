//! What stops EVY from starting, what it says, and the task that starts it for the window.

use evy_host::api::{Draft, StartPart, StartRequest};
use evy_host::engine::EngineHandle;

use super::*;

/// The window's ends of a starter whose parts are fakes.
struct Window {
    requests: mpsc::UnboundedSender<StartRequest>,
    results: mpsc::UnboundedReceiver<Result<(EngineHandle, Observed), StartFailure>>,
    drafts: watch::Receiver<Vec<Draft>>,
}

impl Window {
    fn open(fixture: &HostFixture) -> Window {
        let dir = fixture.dir.clone();
        Self::with_config(fixture, move || {
            Ok(HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir)))
        })
    }

    fn with_config(
        fixture: &HostFixture,
        config: impl Fn() -> anyhow::Result<HostConfig> + Send + 'static,
    ) -> Window {
        let fakes = fixture.fakes.clone();
        let (requests, results, drafts) = Engine::starter_with(config, move |_| {
            let model = Arc::new(NoopModelManager::new());
            EngineParts::new(fakes.adapters(), model, SyncConfig::disabled())
        });
        Window {
            requests,
            results,
            drafts,
        }
    }

    fn ask(&self, request: StartRequest) {
        self.requests.send(request).expect("the starter is gone");
    }

    async fn result(&mut self) -> Result<(EngineHandle, Observed), StartFailure> {
        (timeout(TIMING.timeout(), self.results.recv()).await)
            .expect("no result in time")
            .expect("the starter is gone")
    }

    /// Waits until exactly `drafts` are saved.
    async fn saved(&mut self, drafts: &[Draft]) {
        let same = self.drafts.wait_for(|saved| saved == drafts);
        let reached = timeout(TIMING.timeout(), same).await.is_ok();
        assert!(reached, "{:?}, not {drafts:?}", self.drafts.borrow());
    }

    async fn failure(&mut self) -> StartFailure {
        self.result().await.expect_err("EVY started")
    }
}

async fn stop(handle: EngineHandle) {
    handle.commands.send(Command::Shutdown).unwrap();
    (timeout(TIMING.timeout(), handle.done).await)
        .expect("the engine did not stop in time")
        .unwrap();
}

/// Ends a session that never ran, and with it the lock.
async fn close(window: Window, fixture: &HostFixture) {
    drop(window);
    lock_released(&fixture.dir, "the starter's lock").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_starter_returns_before_anything_is_opened() {
    let fixture = HostFixture::new();
    let (go, held) = std::sync::mpsc::channel::<()>();
    let (reached, mut reads) = mpsc::unbounded_channel();
    let dir = fixture.dir.clone();
    let mut window = Window::with_config(&fixture, move || {
        reached.send(())?;
        held.recv()?;
        Ok(HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir)))
    });
    assert!(reads.try_recv().is_err(), "nothing was asked for yet");
    window.ask(StartRequest::Start);
    (timeout(TIMING.timeout(), reads.recv()).await).expect("the settings are read");
    assert!(!fixture.dir.exists());

    go.send(()).unwrap();
    let (handle, _observed) = window.result().await.expect("EVY starts");
    stop(handle).await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_that_do_not_resolve_create_nothing() {
    let fixture = HostFixture::new();
    let mut window = Window::with_config(&fixture, || anyhow::bail!("no such setting"));
    window.ask(StartRequest::Start);
    let failure = window.failure().await;
    assert_eq!(failure.part, StartPart::Settings);
    assert_eq!(failure.error, "no such setting");
    assert!(!fixture.dir.exists());
}

/// The lock is the starter's: no other EVY gets the folder while a failure is on screen, while
/// EVY runs, or between the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_is_held_from_the_first_start_to_the_end() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    host.shutdown().await;
    drop(host);
    let db = store_file(&fixture, StartPart::ChatStore);
    let saved = std::fs::read(&db).unwrap();
    std::fs::write(&db, WIRE.to_string()).unwrap();

    let mut window = Window::open(&fixture);
    window.ask(StartRequest::Start);
    assert_eq!(window.failure().await.part, StartPart::ChatStore);
    assert_eq!(failure(&fixture).part, StartPart::InUse);

    std::fs::write(&db, saved).unwrap();
    window.ask(StartRequest::Start);
    let (handle, _observed) = window.result().await.expect("EVY starts");
    assert_eq!(failure(&fixture).part, StartPart::InUse);
    stop(handle).await;
    assert_eq!(failure(&fixture).part, StartPart::InUse);
    close(window, &fixture).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_again_starts_after_the_cause_is_gone() {
    let fixture = HostFixture::new();
    let mut other = fixture.ready().await;
    let mut window = Window::open(&fixture);
    window.ask(StartRequest::Start);
    assert_eq!(window.failure().await.part, StartPart::InUse);

    other.shutdown().await;
    drop(other);
    lock_released(&fixture.dir, "the other EVY's lock").await;
    window.ask(StartRequest::Start);
    // One while it opens or runs starts nothing.
    window.ask(StartRequest::Start);
    let (handle, _observed) = window.result().await.expect("EVY starts");
    stop(handle).await;
    assert!(window.results.try_recv().is_err());
}

fn failure(fixture: &HostFixture) -> StartFailure {
    (Host::try_start(&fixture.dir, &fixture.fakes, Opts::default()).err()).expect("EVY started")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_evy_in_the_folder_is_its_own_failure() {
    let fixture = HostFixture::new();
    let mut first = fixture.ready().await;
    let refused = failure(&fixture);
    assert_eq!(refused.part, StartPart::InUse, "{refused}");
    first.shutdown().await;
}

/// A store that cannot be read names itself and its file, and is left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_store_is_named_with_its_file() {
    for part in [StartPart::ChatStore, StartPart::PermissionStore] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        host.shutdown().await;
        drop(host);
        let path = store_file(&fixture, part);
        std::fs::write(&path, WIRE.to_string()).unwrap();

        let refused = failure(&fixture);
        assert_eq!(refused.part, part, "{refused}");
        assert_eq!(refused.path, Some(path.clone()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), WIRE.to_string());
    }
}

/// The store's file as the engine names it: under the folder's real path.
fn store_file(fixture: &HostFixture, part: StartPart) -> PathBuf {
    let layout = DataLayout::new(fixture.dir.canonicalize().unwrap());
    if part == StartPart::ChatStore {
        layout.db()
    } else {
        layout.permissions_db()
    }
}

fn draft(conversation: Option<&str>, id: Option<&str>, text: &str) -> Draft {
    Draft {
        conversation: conversation.map(str::to_owned),
        id: id.map(str::to_owned),
        text: text.to_owned(),
    }
}

/// What I type while the folder is not open yet waits for it. Then it is there before the stores
/// are, and still after a new start of the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_survives_a_failed_start_and_a_restart() {
    let fixture = HostFixture::new();
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let db = store_file(&fixture, StartPart::ChatStore);
    std::fs::write(&db, WIRE.to_string()).unwrap();
    let mut window = Window::open(&fixture);
    let first = draft(None, None, &FX.prompts.greeting);
    window.ask(StartRequest::SaveDraft(first.clone()));
    window.ask(StartRequest::Start);
    assert_eq!(window.failure().await.part, StartPart::ChatStore);
    window.saved(std::slice::from_ref(&first)).await;
    let typed_on = draft(None, None, &FX.prompts.story);
    window.ask(StartRequest::SaveDraft(typed_on.clone()));
    window.saved(std::slice::from_ref(&typed_on)).await;
    close(window, &fixture).await;

    let mut window = Window::open(&fixture);
    assert!(window.drafts.borrow().is_empty(), "nothing is read yet");
    window.ask(StartRequest::Start);
    window.saved(&[typed_on]).await;
    assert_eq!(window.failure().await.part, StartPart::ChatStore);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_is_saved_while_the_engine_runs() {
    let fixture = HostFixture::new();
    let mut window = Window::open(&fixture);
    window.ask(StartRequest::Start);
    let (handle, _observed) = window.result().await.expect("EVY starts");
    let typed = draft(None, None, &FX.prompts.greeting);
    window.ask(StartRequest::SaveDraft(typed.clone()));
    window.saved(std::slice::from_ref(&typed)).await;
    window.ask(StartRequest::SaveDraft(draft(None, None, "")));
    window.saved(&[]).await;
    stop(handle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_message_is_kept_beside_the_draft_of_its_chat() {
    let fixture = HostFixture::new();
    let mut window = Window::open(&fixture);
    window.ask(StartRequest::Start);
    let (handle, _observed) = window.result().await.expect("EVY starts");
    let typed = draft(Some("chat"), None, &FX.prompts.greeting);
    let refused = draft(Some("chat"), Some("message"), &FX.prompts.story);
    let elsewhere = draft(Some("other chat"), None, &FX.prompts.probe);
    let all = [typed.clone(), refused.clone(), elsewhere.clone()];
    for one in &all {
        window.ask(StartRequest::SaveDraft(one.clone()));
    }
    window.saved(&all).await;
    let sent = draft(Some("chat"), None, "");
    window.ask(StartRequest::SaveDraft(sent));
    window.saved(&[refused, elsewhere]).await;
    stop(handle).await;
}

/// `local.json` that cannot be read fails the data folder, and stays as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_local_file_fails_the_data_folder() {
    let fixture = HostFixture::new();
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let path = DataLayout::new(&fixture.dir).local_file();
    std::fs::write(&path, WIRE.to_string()).unwrap();
    let refused = failure(&fixture);
    assert_eq!(refused.part, StartPart::DataFolder, "{refused}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), WIRE.to_string());
    assert!(!DataLayout::new(&fixture.dir).db().exists());

    // Neither can one that EVY may not write: nothing I type would be saved.
    std::fs::remove_file(&path).unwrap();
    let mut window = Window::open(&fixture);
    std::fs::create_dir_all(path.with_extension("json.tmp")).unwrap();
    window.ask(StartRequest::SaveDraft(draft(None, None, "kept in memory")));
    window.ask(StartRequest::Start);
    assert_eq!(window.failure().await.part, StartPart::DataFolder);
}

/// A stop of mine is known before anything is prepared or started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_stop_is_read_before_anything_starts() {
    let fixture = HostFixture::new();
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let saved: Value = serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/local-file.json"
    ))
    .unwrap();
    let path = DataLayout::new(&fixture.dir).local_file();
    std::fs::write(&path, saved["file"].to_string()).unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let hold = &saved["file"]["holds"][0];
    let tool = hold["tool"].as_str().unwrap();
    host.wait_logged(&format!("{tool} stays stopped")).await;
    // Only the line that says EVY starts came before it.
    let logged = |event: &&Event| matches!(event, Event::Log(_));
    assert_eq!(host.seen.iter().filter(logged).count(), 2);
    host.shutdown().await;
}
