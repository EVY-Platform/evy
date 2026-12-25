//! Prompts, replies and what a chat keeps: commits, cancels, imports and synced turns.

use evy_host::api::PromptRefusal;

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompt_streams_then_commits_conversation_and_turn() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = Host::start(&fixture.dir, fakes, Opts::default());

    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.refuses, None);
    assert_eq!(snap.runtime.agent.as_ref().unwrap().name, FX.agent_names.pi);
    assert_eq!(fakes.pi.cleanups(), 1);
    assert_eq!(fakes.hermes.cleanups(), 1);
    assert_eq!(fakes.pi.prepares(), 1);

    let reply = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(reply.runtime, RuntimeKind::Pi);
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert!(reply.thoughts >= 1);
    let conv = reply.conversation_id.clone();

    // The records exist by the time TurnFinished arrives.
    let convs = host.store.conversations().unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].id, conv);
    assert_eq!(convs[0].title, FX.prompts.greeting);
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(Some(&turns[0].id), reply.turn_id.as_ref());
    assert_eq!(turns[0].assistant_text, reply.text);
    assert_eq!(turns[0].user_text, FX.prompts.greeting);
    assert_eq!(turns[0].runtime, RuntimeKind::Pi);
    assert_eq!(host.store.counts().unwrap().records, 2);
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(!row.dirty);
    assert_eq!(row.seen_hash, Store::history_hash(&[turns[0].id.clone()]));

    host.wait_event(|e| matches!(e, Event::StoreChanged)).await;
    let snap = host
        .wait_snap("counts", |s| {
            s.counts.turns == 1 && s.runtime.state == RuntimeState::Ready
        })
        .await;
    assert_eq!(snap.counts.conversations, 1);
    assert_eq!(snap.cursors.get(&snap.host_id), Some(&2));
    assert_eq!(
        snap.runtime.session_id.as_deref(),
        Some(row.session_id.as_str())
    );
    assert!(snap.runtime.last_turn_ms.is_some());
    assert!(snap.runtime.context_used.is_some());
    assert!(snap.active_turn.is_none());

    host.wait_logged("committed").await;
    let log = std::fs::read_to_string(DataLayout::new(&fixture.dir).host_log()).unwrap();
    assert!(log.contains("engine: turn"), "{log}");
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_prompt_reuses_the_native_session() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;

    let first = host.prompt(None, &FX.recall.code.plant).await;
    first.ok();
    let conv = first.conversation_id;
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(
        row.session_id.starts_with(&FX.session_prefixes.native),
        "session/new: {row:?}"
    );

    let second = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(second.ok(), FX.recall.code.answer);
    assert!(fixture.fakes.pi.imports().is_empty());
    let after = host.row(&conv, RuntimeKind::Pi);
    assert_eq!(after.session_id, row.session_id);
    assert!(!after.dirty);
    assert_eq!(after.seen_hash, Store::history_hash(&host.turn_ids(&conv)));
    assert_eq!(host.turn_ids(&conv).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_turn_writes_nothing_and_the_next_prompt_reimports() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let first = host.prompt(None, &FX.recall.code.plant).await;
    first.ok();
    let conv = first.conversation_id;
    let before = host.row(&conv, RuntimeKind::Pi);

    host.begin(Some(&conv), &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    host.send(Command::CancelTurn);
    let cancelled = host.finish(&conv).await;
    assert!(
        cancelled.cancelled && cancelled.turn_id.is_none(),
        "{cancelled:?}"
    );
    assert!(
        cancelled
            .text
            .starts_with(&fill(&FAKE.replies.tick, &[("n", "1")]))
    );
    assert_eq!(
        host.turn_ids(&conv).len(),
        1,
        "a cancelled turn is not recorded"
    );
    let dirty = host.row(&conv, RuntimeKind::Pi);
    assert!(dirty.dirty);
    assert_eq!(dirty.session_id, before.session_id);

    let next = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(next.ok(), FX.recall.code.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert!(
        imports[0]
            .session_id
            .starts_with(&FX.session_prefixes.imported)
    );
    assert_ne!(imports[0].session_id, before.session_id);
    assert_eq!(ids(&imports[0].turns), vec![first.turn_id.clone().unwrap()]);
    let row = host.row(&conv, RuntimeKind::Pi);
    assert_eq!(row.session_id, imports[0].session_id);
    assert!(!row.dirty);
    assert_eq!(fakes.pi.discarded(), vec![before.session_id.clone()]);
    assert!(!fakes.pi.session_file(&before.session_id).exists());

    let conv2 = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv2).await;
    host.send(Command::CancelTurn);
    assert!(host.finish(&conv2).await.cancelled);
    assert!(host.store.conversation(&conv2).unwrap().is_none());
    let reply = host.prompt(Some(&conv2), &FX.prompts.greeting).await;
    reply.ok();
    assert_eq!(
        host.store.conversation(&conv2).unwrap().unwrap().title,
        FX.prompts.greeting
    );
    host.shutdown().await;
    fixture.assert_intact();
}

/// The import itself failing, and the imported session failing to load.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_import_is_retried_under_a_new_session_id() {
    type Fail = fn(&FakeAdapter);
    // What fails, and whether the import itself succeeded before it.
    let faults: [(&str, bool, Fail); 2] = [
        ("import", false, FakeAdapter::fail_next_import),
        ("load", true, FakeAdapter::corrupt_next_import),
    ];
    for (cause, imported, fail) in faults {
        let fixture = HostFixture::new();
        let hermes = &fixture.fakes.hermes;
        let mut host = fixture.ready().await;
        let conv = host.plant().await;
        host.switch(RuntimeKind::Hermes).await;

        fail(hermes);
        let failed = host.prompt(Some(&conv), &FX.recall.code.ask).await;
        assert!(
            failed.turn_id.is_none() && !failed.cancelled,
            "{cause}: {failed:?}"
        );
        let error = failed.error.as_deref().unwrap();
        assert_eq!(error.contains("loading"), imported, "{cause}: {error}");
        assert!(
            host.store
                .runtime_session(&conv, RuntimeKind::Hermes)
                .unwrap()
                .is_none(),
            "{cause}: no mapping after {error}"
        );

        let ok = host.prompt(Some(&conv), &FX.recall.code.ask).await;
        assert!(ok.turn_id.is_some(), "{cause}: {ok:?}");
        assert_eq!(ok.text, FX.recall.code.answer, "{cause}");
        let imports = hermes.imports();
        assert_eq!(imports.len(), 2, "{cause}");
        assert_eq!((imports[0].ok, imports[1].ok), (imported, true), "{cause}");
        assert_ne!(imports[0].session_id, imports[1].session_id, "{cause}");
        assert_eq!(
            host.row(&conv, RuntimeKind::Hermes).session_id,
            imports[1].session_id,
            "{cause}"
        );
        assert_eq!(host.turn_ids(&conv).len(), 2, "{cause}");
        host.shutdown().await;
        fixture.assert_intact();
    }
}

/// A turn that used tools on the other runtime is imported with its reply untouched: the tool
/// record follows the request, so the runtime never reads one as something it once wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_turn_keeps_its_tool_calls_out_of_the_reply() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host.plant().await;
    let other = key_id(&fixture.dir.with_file_name(&FX.layout.other_host));
    let mut peer = remote_turn(&conv, &FX.recall.pet.plant, &FX.remote_turn.reply, now_ms());
    peer.tool_activity = FX.history.tool_activity.clone();
    insert_peer_turn(&host, &other, &peer);

    host.prompt(Some(&conv), &FX.recall.pet.ask).await.ok();
    let import = fakes.pi.imports().pop().unwrap();
    let imported = (import.turns.iter())
        .find(|turn| turn.turn_id == peer.id)
        .unwrap();
    assert_eq!(imported.assistant_text, FX.remote_turn.reply);
    assert!(imported.user_text.starts_with(&FX.recall.pet.plant));
    for call in &FX.history.tool_activity {
        let title = call.title.as_deref().unwrap();
        assert!(imported.user_text.contains(title), "{imported:?}");
        assert!(!imported.assistant_text.contains(title), "{imported:?}");
    }
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_synced_mid_turn_leaves_the_row_dirty_and_the_next_prompt_reimports_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let mut host = Host::ready(&tmp.path().join(&FX.layout.host), &fakes, Opts::default()).await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();

    fakes.pi.hold_turns().unwrap();
    host.begin(Some(&conv), &FX.prompts.long).await;
    host.wait_chunk(&conv).await;
    let other = key_id(&tmp.path().join(&FX.layout.other_host));
    let remote = remote_turn(&conv, &FX.recall.pet.plant, &FX.remote_turn.reply, now_ms());
    insert_peer_turn(&host, &other, &remote);
    fakes.pi.release_turns().unwrap();
    let mine = host.finish(&conv).await;
    mine.ok();

    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(row.dirty, "the native session missed the synced turn");
    let canonical = host.turn_ids(&conv);
    assert_eq!(
        canonical,
        vec![
            first.turn_id.clone().unwrap(),
            remote.id.clone(),
            mine.turn_id.clone().unwrap()
        ]
    );

    let next = host.prompt(Some(&conv), &FX.recall.pet.ask).await;
    assert_eq!(next.ok(), FX.recall.pet.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_eq!(ids(&imports[0].turns), canonical);
    assert_ne!(imports[0].session_id, row.session_id);
    host.shutdown().await;
    assert_intact(&tmp.path().join(&FX.layout.host));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_death_before_the_commit_discards_the_reply() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let hooks = EngineHooks::default();
    let opts = Opts {
        hooks: hooks.clone(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();

    hooks.die_before_commit.store(true, Ordering::SeqCst);
    host.begin(Some(&conv), &FX.recall.pin.plant).await;
    host.wait_done().await;
    let finished = host
        .seen
        .iter()
        .filter(|e| matches!(e, Event::TurnFinished { .. }))
        .count();
    assert_eq!(finished, 1, "the second turn never finished");
    // The runtime finished and saved the reply in its own session; the store did not.
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(row.dirty);
    let native = std::fs::read_to_string(fakes.pi.session_file(&row.session_id)).unwrap();
    assert!(native.contains(&FX.recall.pin.plant), "{native}");
    assert_eq!(host.turn_ids(&conv).len(), 1);
    drop(host);

    let mut host = fixture.ready().await;
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    assert_eq!(host.turn_ids(&conv), vec![first.turn_id.clone().unwrap()]);
    let reply = host.prompt(Some(&conv), &FX.recall.pin.ask).await;
    assert_eq!(reply.ok(), FX.recall.pin.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_eq!(ids(&imports[0].turns), vec![first.turn_id.unwrap()]);
    assert_eq!(
        host.prompt(Some(&conv), &FX.recall.code.ask).await.ok(),
        FX.recall.code.answer
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_death_after_the_commit_keeps_the_turn_once_and_restart_loads_it() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();
    host.kill().await;
    drop(host);

    let mut host = fixture.ready().await;
    let convs = host.store.conversations().unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(
        (convs[0].id.as_str(), convs[0].turn_count),
        (conv.as_str(), 1)
    );
    assert_eq!(host.turn_ids(&conv), vec![first.turn_id.unwrap()]);
    assert_eq!(host.snap().counts.turns, 1);
    // The row is clean; the new connection loads the native session instead of importing.
    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert!(fixture.fakes.pi.imports().is_empty());
    assert_eq!(host.turn_ids(&conv).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

/// A restart under another model keeps the canonical history but never reuses a native session
/// cached for the old model: the next turn re-imports it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_change_on_restart_reimports_instead_of_reusing_a_session() {
    let case = &FX.model_change;
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();
    let before = host.store.turns(&conv).unwrap();
    host.shutdown().await;
    drop(host);
    lock_released(&fixture.dir, "first run released the lock").await;

    let other =
        evy_host::config::Settings::resolve(&evy_host::config::Environment::from_pairs([(
            case.variable.as_str(),
            case.model.as_str(),
        )]))
        .unwrap();
    let opts = || Opts {
        model: Arc::new(NoopModelManager::for_settings(&other)),
        settings: Some(other.clone()),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts()).await;
    assert_eq!(
        host.store.turns(&conv).unwrap(),
        before,
        "history unchanged"
    );
    let row = host
        .store
        .runtime_session(&conv, RuntimeKind::Pi)
        .unwrap()
        .unwrap();
    assert!(row.dirty, "the cached session is stale");
    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_ne!(imports[0].session_id, row.session_id);
    assert_eq!(imports[0].turns.len(), before.len());
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns[..before.len()], before[..]);
    assert_eq!(turns.last().unwrap().model, case.model);
    host.shutdown().await;
    drop(host);
    lock_released(&fixture.dir, "second run released the lock").await;

    // Same model again: the new session is reused, nothing more is imported.
    let mut host = Host::ready(&fixture.dir, fakes, opts()).await;
    host.prompt(Some(&conv), &FX.recall.code.ask).await.ok();
    assert_eq!(fakes.pi.imports().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

fn message_limit() -> usize {
    let limit = LIMITS["engine"]["max_message_bytes"].as_u64().unwrap();
    usize::try_from(limit).unwrap()
}

/// The limit is on the bytes of my own text, and counts nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_over_the_limit_is_refused_with_its_text() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let text = format!("{}a", "é".repeat(message_limit() / "é".len()));
    assert_eq!(text.len(), message_limit() + 1);
    host.refused(None, &text).await;
    assert_eq!(host.refusal(), PromptRefusal::TooLong);
    assert_eq!(fixture.fakes.pi.prompted(), Vec::<String>::new());
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_at_the_limit_is_taken() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let text = "\"".repeat(message_limit());
    let reply = host.prompt(None, &text).await;
    reply.ok();
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}
