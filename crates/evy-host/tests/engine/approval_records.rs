//! Checks and questions over their life: identity, expiry, Stop, restart and recovery.

use evy_contracts::MCP;
use evy_contracts::runtime_names::mcp_tool_name;
use evy_host::log::LogLevel;

use super::approval_decisions::decisions;
use super::*;

async fn held_write_turn(
    host: &mut Host,
    conversation: Option<&str>,
    prompt: &str,
) -> (String, Hook) {
    let chat = host.begin(conversation, prompt).await;
    host.wait_event(|e| {
        matches!(e, Event::Chunk { conversation_id, kind: evy_host::api::ChunkKind::Thought, .. } if conversation_id == &chat)
    })
    .await;
    let hook = host.hook(host.snap().runtime.session_id.expect("live session"));
    (chat, hook)
}

/// A check whose file EVY could not look at within `tools.observe_wait` is refused as
/// unavailable, and still counts for its call: the same call is not checked twice.
#[tokio::test]
async fn a_check_whose_file_could_not_be_looked_at_in_time_is_refused_and_counted() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&FX.approvals.held_reply);
    let write = call("workspace_write");
    let path = publish_fake_write(pi, write);
    let max = LIMITS["tools"]["max_observed_bytes"].as_u64().unwrap();
    std::fs::write(&path, vec![0; usize::try_from(max).unwrap()]).unwrap();
    let opts = Opts::tuned(|o| {
        o.timing.tools.observe_wait = FX.approvals.short.look_wait_ms;
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = held_write_turn(&mut host, None, &FX.approvals.prompt).await;
    let late = hook.check("late", write).await;
    assert!(denied(&late, Denial::Unavailable.as_str()), "{late}");
    let again = hook.check("late", write).await;
    assert!(denied(&again, reason("repeated_call")), "{again}");
    pi.release_reply(&hook.session).unwrap();
    host.finish(&chat).await;
    host.shutdown().await;
}

#[tokio::test]
async fn approval_state_refuses_calls_outside_the_live_turn() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let pi = RuntimeKind::Pi;

    // Outside a turn a check is denied before the engine hears anything.
    let (status, reply) = host.ask_hook(&WIRE["check"]).await;
    assert_eq!(status, 200);
    assert!(denied(&reply, Denial::NoActiveTurn.as_str()), "{reply}");
    // An outcome the engine did not record is an error, never an empty success.
    let (status, _) = host.ask_hook(&WIRE["report"]).await;
    assert_ne!(status, 200);

    // In a turn, a check for a session EVY did not start is denied, and a report for an
    // operation the engine never issued is still not recorded.
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let (status, reply) = host.ask_hook(&WIRE["check"]).await;
    assert_eq!(status, 200);
    assert!(denied(&reply, reason("unknown_session")), "{reply}");
    let (status, _) = host.ask_hook(&WIRE["report"]).await;
    assert_ne!(status, 200);
    let time = host.call_tool(pi, &FX.tools.time, json!({})).await;
    assert!(time.is_ok());

    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    host.shutdown().await;
}

/// How many audit lines the startup recovery of the host in `dir` wrote.
fn recovered_rows(records: &PermissionRecords) -> usize {
    (records.audit().unwrap().iter())
        .filter(|line| line.source == "recovery")
        .count()
}

#[tokio::test]
async fn approval_calls_from_another_session_or_turn_are_refused() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");

    let mut other = hook.clone();
    other.session = WIRE["check"]["session_id"].as_str().unwrap().to_owned();
    assert!(denied(
        &other.check("write", write).await,
        reason("unknown_session")
    ));

    // Each call is checked once: the same id again, allowed or not, is not run again.
    let permitted = hook.check("write", write).await;
    assert!(allowed(&permitted));
    let retried = hook.check("write", write).await;
    assert!(denied(&retried, reason("repeated_call")), "{retried}");
    let empty = hook.check("", write).await;
    assert!(denied(&empty, reason("repeated_call")), "{empty}");
    assert!(host.stop(&chat).await.cancelled);
    let late = hook.check("late", write).await;
    assert!(denied(&late, Denial::NoActiveTurn.as_str()), "{late}");
    host.shutdown().await;
}

#[tokio::test]
async fn approval_two_questions_share_the_checks_deadline() {
    let (_fixture, mut host) = approval_host(short_approvals()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("form", call("mail_send"));
    let access = host.questions(1).await;
    let budget = FX.approvals.short.approval_timeout_ms;
    host.clock.advance(budget / 2);
    host.answer(&access, OwnerDecision::Approve);
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    assert_eq!(action.expires_at_ms, access.expires_at_ms);
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("expired")), "{reply}");
    host.answer(&action, OwnerDecision::Remember);
    let result = host.finish(&chat).await;
    assert_eq!(
        result.error.as_deref(),
        APPROVAL_TEXT["turn_errors"]["expired"].as_str()
    );
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

fn in_state(records: &PermissionRecords, state: &str) -> Vec<String> {
    records.operations_in(state).unwrap()
}

/// A commit that fails partway records nothing. Its call is refused, and EVY stops.
#[tokio::test]
async fn a_dispatch_that_cannot_be_recorded_stops_evy() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (_, hook) = host.streaming(&FX.approvals.prompt).await;
    let db = store_file(&fixture, StartPart::PermissionStore);
    let fault = WriteFault::on(&db, "operations", &[Write::Insert]);
    let refused = hook.check("refused", call("workspace_write")).await;
    assert!(denied(&refused, reason("store_unavailable")), "{refused}");
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::PermissionStore, "{failure}");
    assert_eq!(failure.path, Some(db.clone()));
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    drop((fault, host));
    let stored = rusqlite::Connection::open(&db).unwrap();
    let recorded = stored.query_row("SELECT COUNT(*) FROM operations", [], |row| {
        row.get::<_, i64>(0)
    });
    assert_eq!(recorded.unwrap(), 0);
}

/// A host that dies while an allowed call runs does not run it again. While recovery fails, the host
/// does not start.
#[tokio::test]
async fn approval_a_failed_recovery_fails_the_start_until_it_succeeds() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (_, hook) = host.streaming(&FX.approvals.prompt).await;
    let db = DataLayout::new(&fixture.dir).permissions_db();
    // Allowed and never reported: the host dies while it runs.
    let in_flight = hook.check("in-flight", call("workspace_write")).await;
    assert!(allowed(&in_flight), "{in_flight}");
    let only_in_flight = |records: &PermissionRecords| {
        let [id] =
            (in_state(records, "dispatching").try_into()).expect("one dispatching operation");
        id
    };
    let records = permission_records(&fixture.dir);
    let in_flight: String = only_in_flight(&records);
    host.kill().await;
    drop(host);

    // Opening succeeds. Only the recovery transaction fails: it cannot read the operation.
    let stored = rusqlite::Connection::open(&db).unwrap();
    let kind: String = stored
        .query_row(
            "SELECT kind FROM operations WHERE id = ?1",
            [&in_flight],
            |row| row.get(0),
        )
        .unwrap();
    let set_kind = |kind: &str| {
        stored
            .execute(
                "UPDATE operations SET kind = ?2 WHERE id = ?1",
                [in_flight.as_str(), kind],
            )
            .unwrap()
    };
    set_kind("");
    let starts = fixture.fakes.pi.starts();
    let error = start_error(&fixture);
    assert!(error.contains("recovering the permission store"), "{error}");
    assert_eq!(fixture.fakes.pi.starts(), starts, "no runtime was started");

    set_kind(&kind);
    let records = permission_records(&fixture.dir);
    assert_eq!(only_in_flight(&records), in_flight);
    let state = |id: &str| records.operation_state(id).unwrap();
    for _ in 0..2 {
        // The task the call was part of starts again: Pi can be busy with it.
        let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
        host.wait_snap("Pi runs", |s| s.blocked.is_none()).await;
        assert_eq!(state(&in_flight).as_deref(), Some("unknown"));
        assert_eq!(recovered_rows(&records), 1);
        host.shutdown().await;
    }
}

/// Why the host in `fixture` does not start.
fn start_error(fixture: &HostFixture) -> String {
    let started = Host::try_start(&fixture.dir, &fixture.fakes, Opts::default());
    format!("{:#}", started.err().expect("the start fails"))
}

/// Each file the host needs from its start on: one it cannot open or read fails the start, and
/// the host starts once the file is right.
#[tokio::test]
async fn a_required_file_that_cannot_be_used_fails_the_start() {
    let fixture = HostFixture::new();
    fixture.ready().await.shutdown().await;
    let layout = DataLayout::new(&fixture.dir);
    let starts = fixture.fakes.pi.starts();
    for (path, why) in [
        (
            layout.permissions_db(),
            "the permission store is unavailable",
        ),
        (layout.host_log(), "host.log"),
    ] {
        let aside = path.with_extension("aside");
        std::fs::rename(&path, &aside).unwrap();
        std::fs::create_dir(&path).unwrap();
        let error = start_error(&fixture);
        assert!(error.contains(why), "{error}");
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
    }

    // A record whose origin is not text: the store opens, but its cursors cannot be read.
    let db = rusqlite::Connection::open(layout.db()).unwrap();
    db.execute(
        "INSERT INTO records(id, origin, seq, kind, body)
         VALUES ('unreadable', CAST(x'80' AS TEXT), 1, 'turn', '{}')",
        [],
    )
    .unwrap();
    let error = start_error(&fixture);
    assert!(error.contains("reading the sync cursors"), "{error}");
    db.execute("DELETE FROM records WHERE id = 'unreadable'", [])
        .unwrap();
    drop(db);
    assert_eq!(fixture.fakes.pi.starts(), starts, "no runtime was started");
    fixture.ready().await.shutdown().await;
}

/// EVY waits for a bounded number of reports at once. Past the limit the
/// oldest allowed call is forgotten: its report is not recorded, the newer one's is.
#[tokio::test]
async fn approval_only_the_newest_unreported_calls_are_remembered() {
    let opts = Opts::tuned(|o| {
        o.limits.tools.max_unreported_calls = 1;
    });
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let read = call("workspace_read");
    let older = hook.check("older", read).await;
    assert!(allowed(&older), "{older}");
    let newer = hook.check("newer", read).await;
    assert!(allowed(&newer), "{newer}");
    assert!(hook.report(&older).await.is_none());
    assert!(hook.report(&newer).await.is_some());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// An allow is committed when it is given: nothing waits on it to expire, and its report is
/// recorded whenever it comes in the turn's launch.
#[tokio::test]
async fn approval_an_allow_does_not_expire_and_a_later_check_gets_its_full_time() {
    let (_fixture, mut host) = approval_host(short_approvals()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");
    let permitted = hook.check("write", write).await;
    assert!(allowed(&permitted));
    host.clock.advance(FX.approvals.short.approval_timeout_ms);
    assert!(hook.report(&permitted).await.is_some());
    // A request made after the clock moved still gets its full time.
    let late = host.approve(&hook, "page", call("mail_page")).await;
    assert!(allowed(&late), "{late}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_stop_while_a_question_waits_denies_it_and_grants_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    let reply = host.stop(&chat).await;
    assert!(reply.cancelled && reply.turn_id.is_none());
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    // A late answer changes nothing.
    host.answer(&question, OwnerDecision::Remember);
    host.wait_snap("no question", |s| s.pending_approvals.is_empty())
        .await;
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_switch_drain_keeps_the_question_answerable() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    assert_eq!(host.snap().pending_approvals.len(), 1);
    host.answer(&question, OwnerDecision::Approve);
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    host.stop(&chat).await;
    host.wait_ready(RuntimeKind::Hermes).await;
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_an_unanswered_question_ends_a_background_run_with_a_message() {
    let (script, intent_calls) = counted_intent(|_| None);
    let opts = Opts {
        intent: script,
        ..short_approvals()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    let waiting = hook.ask("page", call("bank_page"));
    let question = host.questions(1).await;
    assert!(question.scheduled);
    host.clock.advance(FX.approvals.short.approval_timeout_ms);
    let failed = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let expired = APPROVAL_TEXT["turn_errors"]["expired"].as_str().unwrap();
    assert!(
        matches!(&failed, Event::TurnFailed { error, cancelled: false, .. } if error == expired),
        "{failed:?}"
    );
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("expired")));
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.turn_ids(&chat).is_empty());
    // Nobody wrote a scheduled turn's prompt just now: it is never read for intent.
    assert_eq!(intent_calls.load(Ordering::SeqCst), 0);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn approval_too_many_questions_stop_the_turn_and_grant_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let first = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    let second = hook.ask("form", call("mail_send"));
    let failed = host.finish(&chat).await;
    let too_many = APPROVAL_TEXT["turn_errors"]["too_many_questions"]
        .as_str()
        .unwrap();
    assert_eq!(failed.error.as_deref(), Some(too_many));
    assert!(!failed.cancelled);
    for waiting in [first, second] {
        assert!(denied(
            &waiting.await.unwrap().unwrap(),
            reason("too_many_questions")
        ));
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_restart_forgets_the_pending_question() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
    let (_chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    host.kill().await;
    drop(host);
    let reply = waiting.await.unwrap();
    assert!(reply.as_ref().is_none_or(|r| !allowed(r)), "{reply:?}");

    fixture.fakes.pi.release_turns().unwrap();
    let mut host = fixture.ready().await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

/// Turning files and commands off (README "To turn commands off", architecture
/// `#permission-rollback`): quit normally, restart with the browser alone in `native_tools` for
/// both runtimes over the same data folder, then turn them on again. Saved grants stay listed
/// and in force, a withdrawn one stays withdrawn, an interrupted dispatch is unknown in the
/// owner's history and never runs again, no question survives, and EVY's time and schedule tools
/// keep working.
#[tokio::test]
async fn approval_turning_browser_only_and_on_keeps_grants_revocations_and_duplicate_prevention() {
    let fx = &FX.rollback;
    let (kept, sent) = (call(&fx.kept), call(&fx.sent));
    let opts = |groups: &[ToolGroup]| Opts {
        settings: Some(
            RuntimeKind::ALL
                .into_iter()
                .fold(evy_host::config::Settings::defaults(), |settings, kind| {
                    settings.with_native_tools(kind, groups).unwrap()
                }),
        ),
        ..Opts::default()
    };
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();

    // Native tools on. One turn saves a page grant that stays in force. The next sends a form,
    // saving its grants when the send is reported; the same send again is covered and its
    // report is lost; then the owner withdraws the send's action grant and leaves a question
    // nobody answers.
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts(&fx.native_tools_on)).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("kept", kept);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().grants.is_empty());
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;
    assert!(host.stop(&chat).await.cancelled);

    let (_, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("sent", sent);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    host.answer(&action, OwnerDecision::Remember);
    let first = waiting.await.unwrap().unwrap();
    assert!(allowed(&first), "{first}");
    assert!(hook.report(&first).await.is_some());
    let saved = host
        .wait_snap("three saved grants", |s| s.grants.len() == 3)
        .await
        .grants;
    let interrupted = hook.check("sent-again", sent).await;
    assert!(allowed(&interrupted), "{interrupted}");
    let withdrawn = (saved.iter())
        .find(|g| g.kind == ApprovalKind::Action)
        .expect("the send's action grant")
        .id
        .clone();
    assert_eq!(host.revoke(&withdrawn).await, RevokeOutcome::Revoked);
    let in_force = host
        .wait_snap("two grants in force", |s| s.grants.len() == 2)
        .await
        .grants;
    assert!(in_force.iter().all(|g| g.id != withdrawn));

    // The send's access grant still covers it, so only the action is asked.
    let waiting = hook.ask("unanswered", sent);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    host.shutdown().await;
    let reply = waiting.await.unwrap();
    assert!(
        reply
            .as_ref()
            .is_none_or(|r| denied(r, reason("cancelled"))),
        "{reply:?}"
    );

    let records = permission_records(&fixture.dir);
    let [dispatched] = in_state(&records, &fx.states.interrupted)
        .try_into()
        .expect("one interrupted send");
    let state = || records.operation_state(&dispatched).unwrap();
    let revoked_at = || records.grant_revoked_at(&withdrawn).unwrap();
    let recovered = || recovered_rows(&records);
    let withdrawn_at = revoked_at().expect("the action grant is withdrawn");
    assert_eq!(recovered(), 0);

    for groups in [&fx.browser_only, &fx.native_tools_on] {
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts(groups)).await;
        let snap = host.snap();
        assert!(snap.pending_approvals.is_empty(), "{groups:?}");
        assert_eq!(snap.grants, in_force, "{groups:?}");
        assert_eq!(revoked_at(), Some(withdrawn_at), "{groups:?}");
        assert_eq!(state().as_ref(), Some(&fx.states.recovered), "{groups:?}");
        // Recovered once, at the first start after the interruption, and never again.
        assert_eq!(recovered(), fx.recovered_events, "{groups:?}");
        let history = host.permissions().await;
        let unknown = (history.iter()).filter(|row| row.outcome == AuditOutcome::Unknown);
        assert_eq!(unknown.count(), 1, "{groups:?}: {history:#?}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let pi = RuntimeKind::Pi;
        assert!(host.call_tool(pi, &FX.tools.time, json!({})).await.is_ok());
        let listed = host.call_tool(pi, &FX.tools.list, json!({})).await;
        assert_eq!(listed.unwrap(), json!([]), "{groups:?}");
        // The interrupted send's key belongs to a launch that is gone.
        assert!(hook.report(&interrupted).await.is_none(), "{groups:?}");
        if groups == &fx.native_tools_on {
            assert!(allowed(&hook.check("kept-again", kept).await));
            assert!(host.snap().pending_approvals.is_empty());
            // The withdrawn one does not: the same send is a new operation that asks for the
            // action again, and declining it sends nothing.
            hook.list_pages("list").await;
            let waiting = hook.ask("sent-again", sent);
            let question = host.questions(1).await;
            assert_eq!(question.kind, ApprovalKind::Action);
            host.answer(&question, OwnerDecision::Decline);
            assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        }
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
    fixture.assert_intact();
}

#[tokio::test]
async fn approval_an_unverified_check_cannot_share_a_native_question_even_with_the_same_id() {
    let fixture = HostFixture::new();
    fixture
        .fakes
        .pi
        .set_chunk_delay_ms(FX.chunk_delays.tool_turn_ms);
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FAKE.keywords.permission).await;
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    assert_eq!(
        decisions(&question),
        [OwnerDecision::Approve, OwnerDecision::Decline]
    );
    let session = host.snap().runtime.session_id.expect("a native session");
    let hook = host.hook(session);
    // A check that needs a question of its own, under the native request's id.
    let waiting = hook.ask(&FAKE.permission.tool_call, call("mail_page"));
    // The second question exceeds the configured limit. Neither may proceed.
    let reply = host.finish(&chat).await;
    assert_eq!(
        reply.error.as_deref(),
        APPROVAL_TEXT["turn_errors"]["too_many_questions"].as_str()
    );
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("too_many_questions")
    ));
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_withdrawn_native_question_cannot_commit_the_turn() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let reply = host.prompt(None, &FAKE.keywords.permission_withdraw).await;
    assert!(reply.cancelled && reply.turn_id.is_none(), "{reply:?}");
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

/// A second native question while the owner has one: Core overflows, retires what was waiting,
/// rejects new tool work, and ends with the too-many error.
#[tokio::test]
async fn approval_native_overflow_stops_the_turn_and_rejects_new_work() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FAKE.keywords.permission_two).await;
    let snap = host
        .wait_snap("native overflow cancels the turn", |s| {
            s.active_turn
                .as_ref()
                .is_some_and(|turn| turn.cancelling && turn.conversation_id == chat)
                && s.pending_approvals.is_empty()
        })
        .await;
    let session = snap.runtime.session_id.expect("a native session");
    let hook = host.hook(session);
    let reply = hook.check("during-overflow", call("mail_page")).await;
    assert!(denied(&reply, reason("no_active_turn")), "{reply}");
    let bogus = json!({"operation": chat});
    assert!(hook.report(&bogus).await.is_none());
    let failed = host.finish(&chat).await;
    let too_many = APPROVAL_TEXT["turn_errors"]["too_many_questions"]
        .as_str()
        .unwrap();
    assert_eq!(failed.error.as_deref(), Some(too_many));
    assert!(!failed.cancelled && failed.turn_id.is_none(), "{failed:?}");
    assert!(host.turn_ids(&chat).is_empty());
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
    // The first question's answer came after its prompt ended, which is no error.
    let errors = (host.seen.iter())
        .filter(|e| matches!(e, Event::Log(line) if line.level == LogLevel::Error));
    assert_eq!(errors.count(), 0, "{:?}", host.tail());
}

#[tokio::test]
async fn approval_a_stop_accepted_before_a_late_normal_end_is_not_committed() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.end_turn_after_cancel();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.wait_chunk(&chat).await;
    let reply = host.stop(&chat).await;
    assert!(reply.cancelled && reply.turn_id.is_none(), "{reply:?}");
    assert!(host.turn_ids(&chat).is_empty());
    host.shutdown().await;
}

/// EVY's own tools run under their own rules: a check of one is allowed without a question or a
/// record, once for each call id.
#[tokio::test]
async fn approval_evys_own_tool_is_allowed_and_not_recorded() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let reply = &FX.approvals.held_reply;
    pi.hold_replies(reply);
    let mut host = fixture.ready().await;
    let (chat, hook) = held_write_turn(&mut host, None, &FX.approvals.prompt).await;
    let tool = mcp_tool_name(&MCP.server_name, &MCP.tools[0].name);
    let own = json!({"tool": tool, "arguments": {}});
    let allow = hook.check("own", &own).await;
    assert!(allowed(&allow), "{allow}");
    let again = hook.check("own", &own).await;
    assert!(denied(&again, reason("repeated_call")), "{again}");
    assert!(hook.report(&allow).await.is_some());
    pi.release_reply(&hook.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), *reply);
    host.shutdown().await;
    let audit = permission_records(&fixture.dir).audit().unwrap();
    assert!(audit.is_empty(), "{audit:?}");
}

/// Each allowed call has one record until its report, kept per session. A call
/// id whose record still waits is refused in any later turn of its session, while another chat
/// may use the same id; reports are recorded whatever order and turn they come in.
#[tokio::test]
async fn approval_a_call_waiting_for_its_report_holds_its_id_in_its_session_only() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let reply = &FX.approvals.held_reply;
    pi.hold_replies(reply);
    let mut host = fixture.ready().await;
    let write = call("workspace_write");
    let prompt = &FX.approvals.prompt;
    let (chat, hook) = held_write_turn(&mut host, None, prompt).await;
    let first = hook.check("call", write).await;
    assert!(allowed(&first), "{first}");
    pi.release_reply(&hook.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), *reply);

    let (other_chat, other) = held_write_turn(&mut host, None, prompt).await;
    assert_ne!(other.session, hook.session);
    let reused = other.check("call", write).await;
    assert!(allowed(&reused), "{reused}");
    pi.release_reply(&other.session).unwrap();
    assert_eq!(host.finish(&other_chat).await.ok(), *reply);

    let (_, again) = held_write_turn(&mut host, Some(&chat), prompt).await;
    assert_eq!(again.session, hook.session);
    let skipped = again.check("call", write).await;
    assert!(denied(&skipped, reason("repeated_call")), "{skipped}");
    let second = again.check("next", write).await;
    assert!(allowed(&second), "{second}");
    // Reported in the reverse order, the earlier turn's last: each report once.
    for allow in [&second, &reused, &first] {
        assert!(again.report(allow).await.is_some(), "{allow}");
        assert!(again.report(allow).await.is_none(), "{allow}");
    }
    pi.release_reply(&again.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), *reply);
    host.shutdown().await;
    let records = permission_records(&fixture.dir);
    assert_eq!(in_state(&records, "completed").len(), 3);
    assert!(in_state(&records, "dispatching").is_empty());
}
