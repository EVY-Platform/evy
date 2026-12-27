//! Saved-chat queries and the worker that answers them.

use evy_host::api::ToolView;

use super::*;

pub(super) fn insert_peer_turn(host: &Host, origin: &str, turn: &TurnBody) {
    let outcome = host
        .store
        .insert_remote(&Record {
            id: turn.id.clone(),
            origin: origin.to_owned(),
            seq: FX.remote_turn.seq,
            kind: RecordKind::Turn,
            body: serde_json::to_value(turn).unwrap(),
        })
        .unwrap();
    assert_eq!(outcome, evy_host::store::InsertOutcome::Inserted);
}

/// The chat list is served from the moment the engine starts: while startup is held inside the
/// runtime's prepare, the saved chats of an earlier run on the same data dir are listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_lists_saved_chats_before_the_runtime_is_ready() {
    let fixture = HostFixture::new();
    let mut earlier = fixture.ready().await;
    let told = earlier.prompt(None, &FX.prompts.greeting).await;
    told.ok();
    earlier.shutdown().await;
    let saved: Vec<ConversationSummary> = earlier
        .store
        .conversations()
        .unwrap()
        .into_iter()
        .map(Into::into)
        .collect();
    assert_eq!(saved.len(), 1);
    drop(earlier);

    let pi = &fixture.fakes.pi;
    let (prepares, starts) = (pi.prepares(), pi.starts());
    let prepare = pi.hold_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.permissions().await;
    assert_eq!(host.list().await, saved);
    // Asked again while startup is known to be stuck in prepare.
    wait_until("startup reaches prepare", || pi.prepares() == prepares + 1).await;
    assert_eq!(host.list().await, saved);
    assert_ne!(host.snap().runtime.state, RuntimeState::Ready);
    assert_eq!(pi.starts(), starts);

    prepare.notify_one();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// A chat whose first turn is still streaming has no saved record yet: opening it is not an
/// error. Neither is opening an id the store has never seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_opens_an_unsaved_chat_mid_turn_and_an_unknown_one_as_empty() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;

    let empty = |id: &str| ConversationHistory {
        conversation_id: id.to_owned(),
        title: None,
        turns: Vec::new(),
        messages: Vec::new(),
    };
    assert_eq!(host.open(&chat).await, empty(&chat));
    assert!(host.list().await.is_empty());
    let unknown = new_id();
    assert_eq!(host.open(&unknown).await, empty(&unknown));

    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_opens_a_saved_chat_with_its_title_schedule_and_tool_activity() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let me = host.snap().host_id;
    let now = now_ms();
    let schedule = schedule_for(
        &host,
        Frequency::Once,
        now,
        now + FX.history.scheduled_due_in_ms,
    );
    host.pass_ms(FX.history.scheduled_due_in_ms);
    let chat = schedule.conversation_id.clone();
    let ran = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let Event::TurnFinished {
        turn_id: scheduled_id,
        ..
    } = ran
    else {
        panic!("the scheduled run failed: {ran:?}");
    };
    let mine = host.prompt(Some(&chat), &FX.prompts.greeting).await;
    mine.ok();
    let other = key_id(&fixture.dir.with_file_name(&FX.layout.other_host));
    // The engine's clock was moved ahead, so the peer's turn is stamped on that clock too.
    let peer_at = now_ms() + FX.history.scheduled_due_in_ms;
    let mut peer = remote_turn(&chat, &FX.recall.pet.plant, &FX.remote_turn.reply, peer_at);
    peer.tool_activity = FX.history.tool_activity.clone();
    insert_peer_turn(&host, &other, &peer);

    let opened = host.open(&chat).await;
    assert_eq!(opened.conversation_id, chat);
    assert_eq!(opened.title.as_deref(), Some(FX.schedule.title.as_str()));
    assert_eq!(opened.turns, host.saved_turns(&chat));
    let ids: Vec<&str> = opened.turns.iter().map(|t| t.id.as_str()).collect();
    let mine_id = mine.turn_id.clone().unwrap();
    assert_eq!(ids, [scheduled_id.as_str(), &mine_id, &peer.id]);
    let scheduled: Vec<bool> = opened.turns.iter().map(|t| t.scheduled).collect();
    assert_eq!(scheduled, [true, false, false]);
    let origins: Vec<&str> = opened.turns.iter().map(|t| t.origin.as_str()).collect();
    assert_eq!(origins, [me.as_str(), &me, &other]);
    assert_eq!(opened.turns[1].assistant_text, mine.text);
    let shown: Vec<ToolView> = (FX.history.tool_activity.iter())
        .map(ToolView::from)
        .collect();
    assert_eq!(opened.turns[2].tool_activity, shown);

    let saved = host.store.conversation(&chat).unwrap().unwrap();
    assert_eq!(
        host.list().await,
        [ConversationSummary {
            id: chat,
            title: FX.schedule.title.clone(),
            updated_at_ms: saved.updated_at_ms,
            turn_count: opened.turns.len() as u64,
        }]
    );
    host.shutdown().await;
    fixture.assert_intact();
}

/// The read that failed is answered, and then the store it was about is on the start screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_read_that_fails_stops_evy() {
    for (part, broken) in [
        (StartPart::ChatStore, "UPDATE records SET body = '{}'"),
        (
            StartPart::PermissionStore,
            "UPDATE audit SET source = 'none'",
        ),
    ] {
        let fixture = HostFixture::new();
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
        let chat = host.plant().await;
        fixture.fakes.pi.hold_turns().unwrap();
        let (_, hook) = host.streaming(&FX.approvals.prompt).await;
        let step = hook.check("step", call("workspace_write")).await;
        assert!(allowed(&step), "{step}");
        assert!(hook.report(&step).await.is_some());
        let path = store_file(&fixture, part);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(broken).unwrap();
        let failed = if part == StartPart::ChatStore {
            answered("the chat", host.ask_open(&chat))
                .await
                .unwrap()
                .is_err()
        } else {
            answered("what EVY did", host.ask_permissions())
                .await
                .unwrap()
                .is_err()
        };
        assert!(failed);
        let failure = host.failure().await;
        assert_eq!((failure.part, failure.path), (part, Some(path)));
    }
}

/// A held read delays only the queries behind it: the engine runs a whole turn meanwhile, the
/// held read sees that turn once released, a request whose reply was dropped is never read,
/// and later queries are answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_holds_a_read_skips_a_dropped_reply_and_answers_later_queries() {
    let fixture = HostFixture::new();
    let gate = Gate::new();
    let opts = Opts {
        hooks: gate.hooks(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let mut held = host.ask_list();
    gate.wait_held().await;

    let reply = host.prompt(None, &FX.prompts.greeting).await;
    reply.ok();
    let chat = reply.conversation_id.clone();
    drop(host.ask_list());
    let next = host.ask_open(&chat);
    assert!(matches!(
        held.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    // One release per read. The held list sees the turn committed while it waited.
    gate.release_one();
    let listed = answered("the held list", held).await.unwrap().unwrap();
    let listed: Vec<&str> = listed.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(listed, [chat.as_str()]);
    // The dropped request was skipped: had it been read, it would have taken this release.
    gate.release_one();
    let opened = answered("the open after the dropped request", next)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.turns, host.saved_turns(&chat));
    assert_eq!(opened.title.as_deref(), Some(FX.prompts.greeting.as_str()));
    gate.release_one();
    assert_eq!(host.list().await.len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Stopping with a read held and another queued: the running read is awaited before the lock
/// goes (and answers), and the queued one is refused unread.
///
/// Startup is held inside the runtime's prepare. Either exit abandons that launch and drops the
/// adapter's gate, which shows the engine began to exit before the test releases the read.
async fn history_exit_with_a_held_read(graceful: bool) {
    let fixture = HostFixture::new();
    let gate = Gate::new();
    let pi = &fixture.fakes.pi;
    let prepare = pi.hold_next_prepare();
    let opts = Opts {
        hooks: gate.hooks(),
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let held = host.ask_list();
    gate.wait_held().await;
    let queued = host.ask_list();
    wait_until("startup reaches prepare", || pi.prepares() == 1).await;

    if graceful {
        host.send(Command::Shutdown);
    } else {
        host.commands = None;
    }
    wait_until("the engine abandons the launch", || {
        Arc::strong_count(&prepare) == 1
    })
    .await;
    // The read still runs: the engine keeps its lock and has not finished.
    assert!(
        DataLayout::new(&fixture.dir).lock().is_err(),
        "the lock was released during a read"
    );
    let done = host.done.as_mut().expect("still running");
    assert!(matches!(
        done.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    gate.release_one();
    let answer = answered("the held read", held).await;
    assert_eq!(answer.expect("the running read answers"), Ok(Vec::new()));
    assert!(
        answered("the queued read", queued).await.is_err(),
        "the queued request was refused unread"
    );
    host.wait_done().await;
    lock_released(&fixture.dir, "the lock released after the held read").await;
    // The sender outlived the engine, and nothing more can be queued on it.
    let (reply, _answer) = oneshot::channel();
    let history = host.history.as_ref().expect("kept alive");
    assert!(history.send(HistoryRequest::List { reply }).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_shutdown_awaits_a_held_read_and_refuses_the_queue() {
    history_exit_with_a_held_read(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_abort_awaits_a_held_read_and_refuses_the_queue() {
    history_exit_with_a_held_read(false).await;
}

/// The store of a read that was on its way when EVY closed is still named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_read_that_fails_as_evy_closes_is_told() {
    let gate = Gate::new();
    let fixture = HostFixture::new();
    let opts = Opts {
        hooks: gate.hooks(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let answer = host.ask_list();
    gate.wait_held().await;
    host.send(Command::Shutdown);
    // The loop has ended by then.
    let stopped = || fixture.fakes.pi.stops() == 1;
    wait_until("the runtime is stopped", stopped).await;
    let path = store_file(&fixture, StartPart::ChatStore);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TABLE conversations").unwrap();

    gate.release_one();
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(failure.path, Some(path));
    let answer = answered("the held read", answer).await;
    assert!(answer.expect("it answers").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_senders_dropped_while_running_leave_prompts_working() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    assert!(host.list().await.is_empty());
    host.history = None;
    let reply = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert_eq!(
        host.turn_ids(&reply.conversation_id),
        [reply.turn_id.clone().unwrap()]
    );
    host.shutdown().await;
    lock_released(&fixture.dir, "the lock released").await;
    fixture.assert_intact();
}

/// A gate that holds each arrival until the test releases it, one per message.
pub(super) struct Gate {
    release: std::sync::mpsc::Sender<()>,
    arrived: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
    pub(super) gate: evy_host::engine::Gate,
}

impl Gate {
    pub(super) fn new() -> Gate {
        let (release, held) = std::sync::mpsc::channel();
        let (arrived, arrivals) = mpsc::unbounded_channel();
        Gate {
            release,
            arrived: tokio::sync::Mutex::new(arrivals),
            gate: evy_host::engine::Gate {
                arrived,
                release: Arc::new(Mutex::new(held)),
            },
        }
    }

    pub(super) fn hooks(&self) -> EngineHooks {
        EngineHooks {
            history_gate: Some(self.gate.clone()),
            ..EngineHooks::default()
        }
    }

    /// Waits until the next arrival is held at the gate.
    pub(super) async fn wait_held(&self) {
        timeout(TIMING.timeout(), self.arrived.lock().await.recv())
            .await
            .expect("nothing reached the gate")
            .expect("the engine dropped the gate");
    }

    pub(super) fn release_one(&self) {
        self.release.send(()).expect("the engine dropped the gate");
    }
}
