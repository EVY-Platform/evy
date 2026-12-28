//! What stops EVY from starting, what it says, and the task that starts it for the window.

use evy_host::api::{Draft, StartRequest, StoreName};
use evy_host::config::Settings;

use super::*;

/// The window's ends of a starter whose parts are fakes.
pub(super) struct Window {
    requests: mpsc::UnboundedSender<StartRequest>,
    results: mpsc::UnboundedReceiver<Result<(EngineHandle, Observed), StartFailure>>,
    drafts: watch::Receiver<Vec<Draft>>,
}

impl Window {
    fn open(fixture: &HostFixture) -> Window {
        Self::offline(&fixture.dir, &fixture.fakes)
    }

    pub(super) fn offline(dir: &Path, fakes: &Fakes) -> Window {
        let dir = dir.to_owned();
        Self::with_config(fakes, move || {
            Ok(HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir)))
        })
    }

    pub(super) fn with_config(
        fakes: &Fakes,
        config: impl Fn() -> anyhow::Result<HostConfig> + Send + 'static,
    ) -> Window {
        Self::with_store(fakes, config, |_| {})
    }

    /// `opened` gets the chat store of each attempt.
    fn with_store(
        fakes: &Fakes,
        config: impl Fn() -> anyhow::Result<HostConfig> + Send + 'static,
        opened: impl Fn(&Arc<Store>) + Send + 'static,
    ) -> Window {
        let fakes = fakes.clone();
        Self::with_parts(config, move |store| {
            opened(store);
            working_parts(&fakes).with_classifier_script(scripts::same_prediction("clears"))
        })
    }

    /// `parts` makes those of each attempt, given its chat store.
    pub(super) fn with_parts(
        config: impl Fn() -> anyhow::Result<HostConfig> + Send + 'static,
        parts: impl Fn(&Arc<Store>) -> EngineParts + Send + 'static,
    ) -> Window {
        let (requests, results, drafts) =
            Engine::starter_with(config, move |_, store| parts(store));
        Window {
            requests,
            results,
            drafts,
        }
    }

    /// The host of the next result, once it is ready. Its clock is the system's.
    pub(super) async fn host(&mut self) -> Host {
        self.host_on(RuntimeKind::Pi).await
    }

    /// The host of the next result, whatever works of it.
    pub(super) async fn started(&mut self) -> Host {
        Host::of(self.result().await.expect("EVY starts"), Clock::manual().1)
    }

    /// [`Self::host`], when it runs on `kind`.
    pub(super) async fn host_on(&mut self, kind: RuntimeKind) -> Host {
        let mut host = self.started().await;
        host.wait_ready(kind).await;
        host
    }

    pub(super) fn ask(&self, request: StartRequest) {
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

    pub(super) async fn failure(&mut self) -> StartFailure {
        self.result().await.expect_err("EVY started")
    }
}

/// Parts that work, but for the classifier, which is EVY's own.
pub(super) fn working_parts(fakes: &Fakes) -> EngineParts {
    let model = Arc::new(NoopModelManager::new());
    EngineParts::new(fakes.adapters(), model, SyncConfig::disabled())
        .with_working_parts()
        .with_intent_script(neutral_intent())
        .with_page_script(scripted_pages().0)
}

/// The stop has to outlast every write that began before it, or **Try again** would open a store that
/// something still writes to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_screen_waits_for_the_last_writer() {
    let fixture = HostFixture::new();
    let (go, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(Some(held));
    let dir = fixture.dir.clone();
    let config = move || Ok(HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir)));
    let mut window = Window::with_store(&fixture.fakes, config, move |store| {
        let Some(held) = held.lock().unwrap().take() else {
            return;
        };
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            held.recv().unwrap();
            store.set_setting("last", "written").unwrap();
        });
    });
    window.ask(StartRequest::Start);
    let mut host = window.host().await;
    let db = store_file(&fixture, StartPart::ChatStore);
    fixture.fakes.pi.hold_turns().unwrap();
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let next = waiting::message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    let fault = WriteFault::on(&db, "waiting_prompts", &[Write::Delete]);
    host.send(Command::WithdrawWaiting {
        message_id: next.message_id.clone(),
    });
    host.wait_done().await;
    drop((fault, host));
    // Asked for too early: nothing opens while the write is held.
    window.ask(StartRequest::Start);
    window.ask(StartRequest::SaveDraft(draft(
        None,
        None,
        "typed meanwhile",
    )));
    window.saved(&[draft(None, None, "typed meanwhile")]).await;
    assert!(window.results.try_recv().is_err(), "the store is in use");

    go.send(()).unwrap();
    let failure = window.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(failure.path, Some(db.clone()));
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    let written = (rusqlite::Connection::open(&db).unwrap()).query_row(
        "SELECT value FROM settings WHERE key = 'last'",
        [],
        |row| row.get::<_, String>(0),
    );
    assert_eq!(written.unwrap(), "written");
    fixture.fakes.pi.release_turns().unwrap();
    window.ask(StartRequest::Start);
    let mut host = window.host().await;
    // The task that ran starts again, before the message that waited.
    assert_eq!(host.wait_started().await.0, chat);
    host.finish(&chat).await.ok();
    host.echoes_next(&next).await;
    host.shutdown().await;
}

impl Host {
    /// Waits until the engine stopped by itself. Returns the part that failed.
    pub(super) async fn failure(&mut self) -> StartFailure {
        self.wait_done().await;
        let failure = self.observed.failure().await;
        failure.expect("the engine stopped for another reason")
    }
}

/// The turn that EVY gives up on as it closes ends in the store too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_cannot_be_ended_as_evy_closes_is_told() {
    let (fixture, mut host, chat) = waiting::working(Opts::default()).await;
    let next = waiting::message(&new_id(), &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    // Its session never opens, so it does not stop when it is told to.
    fixture.fakes.pi.hold_sessions().unwrap();
    assert!(host.stop(&chat).await.cancelled);
    host.wait_started().await;
    let db = store_file(&fixture, StartPart::ChatStore);
    let _fault = WriteFault::on(&db, "waiting_prompts", &[Write::Delete]);
    host.send(Command::Shutdown);
    host.wait_logged("shutdown requested").await;
    let settings = Settings::defaults();
    host.clock.advance(settings.engine().shutdown_turn_wait);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(failure.path, Some(db));
    host.wait_logged(&format!("stopped: {failure}")).await;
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
    let mut window = Window::with_config(&fixture.fakes, move || {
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
    let mut window = Window::with_config(&fixture.fakes, || anyhow::bail!("no such setting"));
    window.ask(StartRequest::Start);
    let failure = window.failure().await;
    assert_eq!(failure.part, StartPart::Settings);
    assert_eq!(failure.error, "no such setting");
    assert_eq!(failure.cause, None);
    assert!(!fixture.dir.exists());
}

/// The app words this one, so it is told apart from settings that are wrong.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_home_folder_is_a_cause_of_its_own() {
    let fixture = HostFixture::new();
    let mut window = Window::with_config(&fixture.fakes, || {
        let nothing_set = evy_host::config::Environment::from_pairs([("LANG", "C")]);
        let settings = Settings::resolve(&nothing_set)?;
        let dir = settings.host().data_dir()?.to_owned();
        Ok(HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir)))
    });
    window.ask(StartRequest::Start);
    let failure = window.failure().await;
    assert_eq!(failure.part, StartPart::Settings);
    assert_eq!(failure.cause, Some(StartCause::NoHomeFolder), "{failure}");
}

/// The numbers the app shows are read from the chat store after each change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_that_cannot_be_read_stop_evy() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let path = store_file(&fixture, StartPart::ChatStore);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE runtime_sessions").unwrap();
    host.send(Command::AddPeer(key_id(
        &fixture.dir.with_file_name(&FX.layout.peers[0]),
    )));
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(failure.path, Some(path));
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
pub(super) fn store_file(fixture: &HostFixture, part: StartPart) -> PathBuf {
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
    let mut saved: Value = serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/local-file.json"
    ))
    .unwrap();
    saved["file"]["stores"] = json!({});
    saved["file"]["computers"] = json!([]);
    let path = DataLayout::new(&fixture.dir).local_file();
    std::fs::write(&path, saved["file"].to_string()).unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let hold = &saved["file"]["holds"][0];
    let tool = hold["tool"].as_str().unwrap();
    host.wait_logged(&format!("{tool} waits for me")).await;
    // Only the line that says EVY starts came before it.
    let logged = |event: &&Event| matches!(event, Event::Log(_));
    assert_eq!(host.seen.iter().filter(logged).count(), 2);
    host.shutdown().await;
}

/// EVY ran on this computer before, so it does not start there for the first time.
pub(super) fn ran_before(fixture: &HostFixture) {
    let layout = DataLayout::new(&fixture.dir);
    if layout.local_file().exists() {
        return;
    }
    std::fs::create_dir_all(&fixture.dir).unwrap();
    let settings = Settings::defaults();
    drop(Store::open(&layout.db(), &settings.engine().store).unwrap());
    let stores = json!({"chat": {"created_at_ms": 1}});
    let local = json!({"stores": stores, "drafts": [], "holds": [], "computers": []});
    std::fs::write(layout.local_file(), local.to_string()).unwrap();
}

/// `local.json` as it is on disk.
pub(super) fn local_file(fixture: &HostFixture) -> Value {
    let path = DataLayout::new(&fixture.dir).local_file();
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// When the start recorded the store of `part`, if it did.
fn recorded(fixture: &HostFixture, part: StartPart) -> Option<i64> {
    let name = if part == StartPart::ChatStore {
        "chat"
    } else {
        "permissions"
    };
    local_file(fixture)["stores"][name]["created_at_ms"].as_i64()
}

/// Replaces the store records of `local.json` by none.
fn forget_stores(fixture: &HostFixture) {
    let mut local = local_file(fixture);
    local["stores"] = json!({});
    std::fs::write(
        DataLayout::new(&fixture.dir).local_file(),
        local.to_string(),
    )
    .unwrap();
}

const STORES: [StartPart; 2] = [StartPart::ChatStore, StartPart::PermissionStore];

/// A host that ran, saved one chat and one permission, and stopped. Returns the chat's id.
async fn set_up(fixture: &HostFixture) -> String {
    let mut host = fixture.ready().await;
    let chat = host.plant().await;
    host.shutdown().await;
    let permissions = store_file(fixture, StartPart::PermissionStore);
    let db = rusqlite::Connection::open(permissions).unwrap();
    db.execute_batch(
        "INSERT INTO grants (id, owner, host, category, kind, issued_at_ms, expires_at_ms)
         VALUES ('kept', 'owner', 'host', 'email', 'access', 0, 1)",
    )
    .unwrap();
    chat
}

fn grants(fixture: &HostFixture) -> i64 {
    let path = store_file(fixture, StartPart::PermissionStore);
    let db = rusqlite::Connection::open(path).unwrap();
    db.query_row("SELECT count(*) FROM grants", [], |row| row.get(0))
        .unwrap()
}

async fn assert_kept(fixture: &HostFixture, chat: &str) {
    let mut host = fixture.ready().await;
    assert_eq!(host.turn_ids(chat).len(), 1);
    host.shutdown().await;
    drop(host);
    assert_eq!(grants(fixture), 1);
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_start_after_printing_an_id_creates_both_stores() {
    let fixture = HostFixture::new();
    // `--print-id`, and a start that ended right after it took the lock.
    key_id(&fixture.dir);
    drop(DataLayout::new(&fixture.dir).lock().unwrap());
    let before = now_ms();
    let mut host = fixture.ready().await;
    host.shutdown().await;
    for part in STORES {
        let at = recorded(&fixture, part).expect("the store is recorded");
        assert!((before..=now_ms()).contains(&at), "{part:?}");
    }
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_setup_interrupted_between_the_stores_is_finished() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = host.plant().await;
    host.shutdown().await;
    drop(host);
    let permissions = store_file(&fixture, StartPart::PermissionStore);
    for leftover in [None, Some("")] {
        std::fs::remove_file(&permissions).unwrap();
        if let Some(bytes) = leftover {
            std::fs::write(&permissions, bytes).unwrap();
        }
        let mut local = local_file(&fixture);
        local["stores"]
            .as_object_mut()
            .unwrap()
            .remove("permissions");
        let path = DataLayout::new(&fixture.dir).local_file();
        std::fs::write(path, local.to_string()).unwrap();

        let mut host = fixture.ready().await;
        assert_eq!(host.turn_ids(&chat).len(), 1);
        host.shutdown().await;
        drop(host);
        assert!(recorded(&fixture, StartPart::PermissionStore).is_some());
        fixture.assert_intact();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_made_before_its_record_is_kept() {
    let fixture = HostFixture::new();
    let chat = set_up(&fixture).await;
    forget_stores(&fixture);
    assert_kept(&fixture, &chat).await;
    for part in STORES {
        assert!(recorded(&fixture, part).is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_local_file_keeps_both_stores() {
    let fixture = HostFixture::new();
    let chat = set_up(&fixture).await;
    std::fs::remove_file(DataLayout::new(&fixture.dir).local_file()).unwrap();
    assert_kept(&fixture, &chat).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_truncated_store_is_broken_and_stays_empty() {
    for part in STORES {
        let fixture = HostFixture::new();
        set_up(&fixture).await;
        let path = store_file(&fixture, part);
        std::fs::write(&path, "").unwrap();
        for _ in 0..2 {
            assert_eq!(failure(&fixture).part, part);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "{part:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_store_after_setup_is_broken_not_created() {
    for part in STORES {
        let fixture = HostFixture::new();
        set_up(&fixture).await;
        let path = store_file(&fixture, part);
        std::fs::remove_file(&path).unwrap();
        for _ in 0..2 {
            let refused = failure(&fixture);
            assert_eq!(refused.part, part);
            assert_eq!(refused.path.as_deref(), Some(path.as_path()));
            assert!(!path.exists(), "{part:?}");
        }
    }
}

/// A later version of EVY has one table more: an older store gets it and keeps its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_chat_store_gains_a_table_the_package_added() {
    let fixture = HostFixture::new();
    let chat = set_up(&fixture).await;
    let db = rusqlite::Connection::open(store_file(&fixture, StartPart::ChatStore)).unwrap();
    db.execute_batch("DROP TABLE waiting_prompts").unwrap();
    drop(db);
    let mut host = fixture.ready().await;
    // Saving a turn uses the table.
    host.prompt(Some(&chat), &FX.recall.code.ask).await.ok();
    assert_eq!(host.turn_ids(&chat).len(), 2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permission_store_with_another_schema_is_refused() {
    let fixture = HostFixture::new();
    set_up(&fixture).await;
    let path = store_file(&fixture, StartPart::PermissionStore);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE notes (text TEXT)").unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let refused = failure(&fixture);
    assert_eq!(refused.part, StartPart::PermissionStore);
    assert!(refused.error.contains("schema"), "{refused}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Every file of `folder` whose name starts with `name`, by its name, with what it holds.
fn files_of(folder: &Path, name: &str) -> BTreeMap<String, Vec<u8>> {
    (std::fs::read_dir(folder).unwrap())
        .map(|entry| entry.unwrap())
        .map(|entry| (entry.file_name().into_string().unwrap(), entry.path()))
        .filter(|(file, _)| file.starts_with(name))
        .map(|(file, path)| (file, std::fs::read(path).unwrap()))
        .collect()
}

/// The store and SQLite's files beside it get the new name, byte for byte, and only that store is
/// made again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_fresh_moves_the_files_aside_and_creates_the_store() {
    for (store, part) in [
        (StoreName::Chat, StartPart::ChatStore),
        (StoreName::Permissions, StartPart::PermissionStore),
    ] {
        let fixture = HostFixture::new();
        let chat = set_up(&fixture).await;
        let path = store_file(&fixture, part);
        std::fs::write(&path, WIRE.to_string()).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        let folder = path.parent().unwrap();
        for side in ["-wal", "-shm", "-journal"] {
            std::fs::write(folder.join(format!("{name}{side}")), side).unwrap();
        }
        let before = files_of(folder, name);
        assert_eq!(before.len(), 4);

        let mut window = Window::open(&fixture);
        window.ask(StartRequest::Start);
        assert_eq!(window.failure().await.part, part);
        let left = files_of(folder, name);
        assert_eq!(left[name], before[name], "a failed start changes nothing");
        window.ask(StartRequest::StartFresh(store));
        let mut host = window.host().await;
        let turns = host.turn_ids(&chat).len();
        host.shutdown().await;
        drop(host);

        let moved = files_of(folder, &format!("{name}.broken-"));
        let stamp = moved.keys().next().expect("a moved file").clone();
        let expected: BTreeMap<String, Vec<u8>> = (left.into_iter())
            .map(|(file, bytes)| (file.replacen(name, &stamp, 1), bytes))
            .collect();
        assert_eq!(moved, expected);
        let kept = [turns, usize::try_from(grants(&fixture)).unwrap()];
        let new = match store {
            StoreName::Chat => [0, 1],
            StoreName::Permissions => [1, 0],
        };
        assert_eq!(kept, new, "turns and permissions after {store:?}");
        fixture.assert_intact();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_new_permission_store_carries_its_creation_time() {
    let fixture = HostFixture::new();
    set_up(&fixture).await;
    let [chat, first] = STORES.map(|part| recorded(&fixture, part).unwrap());
    let before = now_ms();
    let mut window = Window::open(&fixture);
    window.ask(StartRequest::StartFresh(StoreName::Permissions));
    let mut host = window.host().await;
    host.shutdown().await;
    let made = recorded(&fixture, StartPart::PermissionStore).unwrap();
    assert!(first < before);
    assert!((before..=now_ms()).contains(&made));
    assert_eq!(recorded(&fixture, StartPart::ChatStore), Some(chat));
}

/// A permission I saved is gone with the store: the same step asks me again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_saved_permissions_evy_asks_again() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");
    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    host.answer(&action, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("saved grants", |s| s.grants.len() == 2)
        .await;
    host.stop(&chat).await;
    host.shutdown().await;
    drop(host);

    let mut window = Window::open(&fixture);
    window.ask(StartRequest::StartFresh(StoreName::Permissions));
    let mut host = window.host().await;
    assert!(host.snap().grants.is_empty());
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("again", form);
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    host.stop(&chat).await;
    host.shutdown().await;
}

/// My stops and drafts are in `local.json`, which a new chat history leaves alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_chat_history_keeps_a_stop() {
    let fixture = HostFixture::new();
    set_up(&fixture).await;
    let mut local = local_file(&fixture);
    // Of the agent that is not in use: the stop of a part that works after all is over.
    local["holds"] = json!([{"tool": "hermes", "why": "stopped"}]);
    let kept = draft(None, None, &FX.prompts.greeting);
    local["drafts"] = json!([kept]);
    let path = DataLayout::new(&fixture.dir).local_file();
    std::fs::write(path, local.to_string()).unwrap();

    let mut window = Window::open(&fixture);
    window.ask(StartRequest::StartFresh(StoreName::Chat));
    let mut host = window.started().await;
    host.wait_logged("hermes waits for me").await;
    let logged = |event: &&Event| matches!(event, Event::Log(_));
    assert_eq!(host.seen.iter().filter(logged).count(), 2);
    host.shutdown().await;
    assert_eq!(local_file(&fixture)["holds"], local["holds"]);
    window.saved(&[kept]).await;
}
