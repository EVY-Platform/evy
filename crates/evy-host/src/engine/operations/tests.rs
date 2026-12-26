use std::sync::{Arc, Barrier};
use std::time::Duration;

use evy_test_support::faults::{self, Write, WriteFault};

use super::*;
use crate::engine::grants::GrantId;
use crate::engine::grants::tests::{FX, new_grant, op, open, settings};
use crate::engine::policy::table::Reason;
use crate::engine::policy::{Destination, Operation, Place, assess};

fn category(op: &Operation) -> Category {
    assess(op).category
}

fn prompt() -> Authority {
    Authority::PromptResponse {
        expires_at_ms: FX.now_ms + FX.answer_ms,
    }
}

fn dispatch(
    store: &PermissionStore,
    op: &Operation,
    authority: &[(Kind, Authority)],
    now_ms: i64,
) -> Result<DispatchPermit, Refusal> {
    store.dispatch(op, &category(op), authority, &[], now_ms)
}

fn code<T: std::fmt::Debug>(result: Result<T, Refusal>) -> Code {
    match result {
        Err(Refusal::Refused(code)) => code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn outcomes(store: &PermissionStore) -> Vec<AuditOutcome> {
    let mut views = store.history(usize::MAX).unwrap();
    views.reverse();
    views.into_iter().map(|v| v.outcome).collect()
}

fn audit_dump(store: &PermissionStore) -> String {
    let conn = store.lock();
    let mut stmt = conn
        .prepare(
            "SELECT quote(ts_ms) || quote(operation) || quote(grant_id) || quote(generation)
                 || quote(kind) || quote(category) || quote(source)
                 || quote(reason) || quote(outcome) || quote(check_source)
             FROM audit",
        )
        .unwrap();
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n")
}

#[test]
fn operations_dispatch_once_and_record_the_outcome() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    let authority = [(Kind::Action, prompt())];
    let checks = [(Kind::Action, CheckSource::Classifier)];
    let permit = store
        .dispatch(&send, &category(&send), &authority, &checks, FX.now_ms)
        .unwrap();
    assert_eq!(permit.operation(), send.id());
    let added: Vec<_> = (store.history(usize::MAX).unwrap().into_iter())
        .map(|view| (view.outcome, view.added_by_evy))
        .collect();
    assert_eq!(
        added,
        [
            (AuditOutcome::Dispatched, false),
            (AuditOutcome::Allowed, true)
        ]
    );
    assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
    assert_eq!(
        authorities_in(&store.lock(), send.id()).unwrap(),
        [(Kind::Action, Source::Prompt)]
    );
    let audit = audit_dump(&store);
    assert_eq!(
        code(dispatch(&store, &send, &authority, FX.now_ms)),
        Code::AlreadyDispatched
    );
    assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
    assert_eq!(audit_dump(&store), audit);

    store
        .record_outcome(
            send.id(),
            &Outcome::Completed {
                provider_ref: Some(FX.secret_marker.clone()),
            },
            FX.now_ms,
        )
        .unwrap();
    assert_eq!(store.state(send.id()).unwrap(), Some(State::Completed));
    assert_eq!(
        code(store.record_outcome(send.id(), &Outcome::Unknown, FX.now_ms)),
        Code::NotRecordable
    );
    assert_eq!(
        code(store.record_outcome("never-dispatched", &Outcome::Unknown, FX.now_ms)),
        Code::UnknownOperation
    );
    assert_eq!(
        outcomes(&store),
        [
            AuditOutcome::Allowed,
            AuditOutcome::Dispatched,
            AuditOutcome::Completed
        ]
    );
}

/// Every refusal at the store: a withdrawn, disconnected or expired grant, one that covers
/// something else and one that never existed.
#[test]
fn operations_refused_dispatch_leaves_no_record() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
    let action = new_grant("email_action");
    let disconnected = store.grant(&action, FX.now_ms).unwrap();
    let account = action.account.as_deref().unwrap();
    assert_eq!(store.disconnect(account, FX.now_ms).unwrap(), 1);
    let revoked = store.grant(&action, FX.now_ms).unwrap();
    assert!(store.revoke(&revoked, FX.now_ms).unwrap());
    let kept = store.grant(&action, FX.now_ms).unwrap();
    let elsewhere = store
        .grant(&new_grant("documents_edit"), FX.now_ms)
        .unwrap();
    let unknown = GrantId::from("never-saved".to_owned());
    let audit = audit_dump(&store);

    let send = op("send-1", "send");
    for (grant, now_ms, expected) in [
        (revoked, FX.now_ms, Code::GrantRevoked),
        (disconnected, FX.now_ms, Code::AccountDisconnected),
        (kept.clone(), FX.now_ms + life, Code::AuthorityExpired),
        (elsewhere, FX.now_ms, Code::GrantMismatch),
        (unknown, FX.now_ms, Code::UnknownGrant),
    ] {
        let authority = [(Kind::Action, Authority::Grant(grant))];
        assert_eq!(code(dispatch(&store, &send, &authority, now_ms)), expected);
        assert_eq!(store.state(send.id()).unwrap(), None, "{expected:?}");
        assert_eq!(audit_dump(&store), audit, "{expected:?}");
    }
    let authority = [(Kind::Action, Authority::Grant(kept))];
    assert!(dispatch(&store, &send, &authority, FX.now_ms + life - 1).is_ok());
}

#[test]
fn operations_failed_dispatch_records_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    let authority = [(Kind::Action, prompt())];
    for table in ["operations", "authorities", "audit"] {
        let fault = WriteFault::on(store.path(), table, &[Write::Insert]);
        let Err(Refusal::Unavailable(error)) = dispatch(&store, &send, &authority, FX.now_ms)
        else {
            panic!("the {table} insert did not fail the dispatch");
        };
        assert!(error.to_string().contains(faults::MESSAGE), "{error}");
        drop(fault);
        assert_eq!(store.state(send.id()).unwrap(), None, "{table}");
        let held = authorities_in(&store.lock(), send.id()).unwrap();
        assert!(held.is_empty(), "{table}");
        assert!(outcomes(&store).is_empty(), "{table}");
    }
    assert!(dispatch(&store, &send, &authority, FX.now_ms).is_ok());
}

#[test]
fn operations_double_dispatch_gives_one_permit() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(open(tmp.path()));
    let other = Arc::new(open(tmp.path()));
    let send = Arc::new(op("send-1", "send"));
    let barrier = Arc::new(Barrier::new(4));
    let threads: Vec<_> = [&store, &store, &other, &other]
        .into_iter()
        .map(|s| {
            let (s, send, barrier) = (Arc::clone(s), Arc::clone(&send), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                dispatch(&s, &send, &[(Kind::Action, prompt())], FX.now_ms)
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    for result in results.into_iter().filter(Result::is_err) {
        assert_eq!(code(result), Code::AlreadyDispatched);
    }
}

#[test]
fn operations_concurrent_revoke_and_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(open(tmp.path()));
    let mut dispatched = 0;
    let mut refused = 0;
    for round in 0..FX.race_rounds {
        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let send = Arc::new(op(&format!("send-{round}"), "send"));
        let authority = [(Kind::Action, Authority::Grant(grant.clone()))];
        let barrier = Arc::new(Barrier::new(2));
        let dispatcher = {
            let (store, send, barrier) =
                (Arc::clone(&store), Arc::clone(&send), Arc::clone(&barrier));
            let authority = authority.clone();
            std::thread::spawn(move || {
                barrier.wait();
                dispatch(&store, &send, &authority, FX.now_ms)
            })
        };
        let revoker = {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                store.revoke(&grant, FX.now_ms).unwrap()
            })
        };
        let permit = dispatcher.join().unwrap();
        assert!(revoker.join().unwrap());
        match permit {
            Ok(_) => {
                dispatched += 1;
                assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
            }
            Err(e) => {
                refused += 1;
                assert_eq!(e.code(), Some(Code::GrantRevoked));
                assert_eq!(store.state(send.id()).unwrap(), None);
            }
        }
        assert!(dispatch(&store, &send, &authority, FX.now_ms).is_err());
    }
    assert_eq!(dispatched + refused, FX.race_rounds);
}

#[test]
fn operations_expired_prompt_response_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    let authority = [(Kind::Action, prompt())];
    let late = FX.now_ms + FX.answer_ms;
    assert_eq!(
        code(dispatch(&store, &send, &authority, late)),
        Code::AuthorityExpired
    );
    assert_eq!(store.state(send.id()).unwrap(), None);
    assert!(outcomes(&store).is_empty());
    assert!(dispatch(&store, &send, &authority, late - 1).is_ok());
}

#[test]
fn operations_reissue_does_not_resurrect_expired_authority() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
    let old = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
    let later = FX.now_ms + life;
    let renewed = store.grant(&new_grant("email_action"), later).unwrap();
    assert_ne!(old, renewed);
    let send = op("send-1", "send");
    let on = |grant| [(Kind::Action, Authority::Grant(grant))];
    assert_eq!(
        code(dispatch(&store, &send, &on(old), later)),
        Code::AuthorityExpired
    );
    assert_eq!(store.state(send.id()).unwrap(), None);
    assert!(dispatch(&store, &send, &on(renewed), later).is_ok());
}

#[test]
fn operations_owner_request_counts_once_and_never_scheduled() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    let request = [(Kind::Action, Authority::OwnerRequest)];
    assert!(dispatch(&store, &send, &request, FX.now_ms).is_ok());
    assert_eq!(
        code(dispatch(&store, &send, &request, FX.now_ms)),
        Code::AlreadyDispatched
    );

    let mut turn = FX.turn.clone();
    turn.source = TaskSource::Scheduled;
    let example = &FX.operations["send"];
    let scheduled = Operation::new(
        "send-2",
        turn,
        example.facts.clone(),
        example.parameters.clone(),
    )
    .unwrap();
    assert_eq!(
        code(dispatch(&store, &scheduled, &request, FX.now_ms)),
        Code::InvalidAuthority
    );
    assert_eq!(store.state(scheduled.id()).unwrap(), None);
    let twice = op("send-3", "send");
    let both = [
        (Kind::Action, Authority::OwnerRequest),
        (Kind::Action, prompt()),
    ];
    assert_eq!(
        code(dispatch(&store, &twice, &both, FX.now_ms)),
        Code::InvalidAuthority
    );
    assert_eq!(store.state(twice.id()).unwrap(), None);
}

#[test]
fn operations_no_automatic_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    let authority = [(Kind::Action, prompt())];
    dispatch(&store, &send, &authority, FX.now_ms).unwrap();
    store
        .record_outcome(send.id(), &Outcome::Failed, FX.now_ms)
        .unwrap();
    assert_eq!(store.recover(FX.now_ms).unwrap(), 0);
    assert_eq!(store.state(send.id()).unwrap(), Some(State::Failed));
    assert_eq!(
        code(dispatch(&store, &send, &authority, FX.now_ms)),
        Code::AlreadyDispatched
    );
}

#[test]
fn operations_restart_recovers_without_guessing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
    let sent = op("send-1", "send");
    let on_grant = op("send-2", "send");
    let done = op("send-3", "send");
    let request = [(Kind::Action, Authority::OwnerRequest)];
    let granted = [(Kind::Action, Authority::Grant(grant))];
    dispatch(&store, &sent, &request, FX.now_ms).unwrap();
    dispatch(&store, &on_grant, &granted, FX.now_ms).unwrap();
    dispatch(&store, &done, &request, FX.now_ms).unwrap();
    let completed = Outcome::Completed { provider_ref: None };
    store
        .record_outcome(done.id(), &completed, FX.now_ms)
        .unwrap();
    drop(store);

    let store = open(tmp.path());
    assert_eq!(store.recover(FX.now_ms).unwrap(), 2);
    for (interrupted, authority) in [(&sent, &request), (&on_grant, &granted)] {
        assert_eq!(store.state(interrupted.id()).unwrap(), Some(State::Unknown));
        assert_eq!(
            code(dispatch(&store, interrupted, authority, FX.now_ms)),
            Code::AlreadyDispatched
        );
    }
    assert_eq!(store.state(done.id()).unwrap(), Some(State::Completed));
    assert_eq!(store.unresolved().unwrap(), [sent.id(), on_grant.id()]);
    assert_eq!(
        store
            .lookup(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
            .len(),
        1
    );
    let recent: Vec<_> = (store.history(usize::MAX).unwrap().into_iter())
        .take(3)
        .map(|v| v.outcome)
        .collect();
    assert_eq!(
        recent,
        [
            AuditOutcome::Unknown,
            AuditOutcome::Unknown,
            AuditOutcome::Completed
        ]
    );
    assert_eq!(store.recover(FX.now_ms).unwrap(), 0);
}

/// A command that timed out may still run: it did not fail.
#[test]
fn an_unknown_report_is_recorded_as_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    for (reported, state) in [
        (evy_contracts::Outcome::Completed, State::Completed),
        (evy_contracts::Outcome::Failed, State::Failed),
        (evy_contracts::Outcome::Unknown, State::Unknown),
    ] {
        let send = op(reported.as_str(), "send");
        dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
        (store.record_outcome(send.id(), &reported.into(), FX.now_ms)).unwrap();
        assert_eq!(store.state(send.id()).unwrap(), Some(state));
    }
}

#[test]
fn operations_unknown_result_can_be_reconciled() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let send = op("send-1", "send");
    dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
    store
        .record_outcome(send.id(), &Outcome::Unknown, FX.now_ms)
        .unwrap();
    assert_eq!(store.unresolved().unwrap(), [send.id()]);
    // Still unknown is no news: the history does not repeat it.
    let audit = audit_dump(&store);
    store
        .record_outcome(send.id(), &Outcome::Unknown, FX.now_ms)
        .unwrap();
    assert_eq!(audit_dump(&store), audit);
    store
        .record_outcome(
            send.id(),
            &Outcome::Completed { provider_ref: None },
            FX.now_ms,
        )
        .unwrap();
    assert!(store.unresolved().unwrap().is_empty());
    assert_eq!(
        code(store.record_outcome(send.id(), &Outcome::Failed, FX.now_ms)),
        Code::NotRecordable
    );
}

#[test]
fn operations_audit_keeps_no_content() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let secrets: Vec<String> = (0..4)
        .map(|_| format!("{}{}", FX.secret_marker, uuid::Uuid::new_v4().simple()))
        .collect();
    let example = &FX.operations["send"];
    let mut facts = example.facts.clone();
    facts.destination = Destination::new(Place::External, Some(secrets[0].clone())).unwrap();
    facts.resource.document = Some(secrets[1].clone());
    facts.target_version = Some(secrets[2].clone());
    let mut parameters = example.parameters.clone();
    parameters[FX.secret_marker.as_str()] = serde_json::Value::String(secrets[3].clone());
    let send = Operation::new("send-1", FX.turn.clone(), facts, parameters).unwrap();
    let category = category(&send);

    store
        .record_decision(
            &send,
            &Event {
                kind: Some(Kind::Action),
                category,
                source: Source::Policy,
                verdict: Verdict::Requested,
                reason: Some(AuditReason::Policy(Reason::ConsequentialAction)),
                check: Some(CheckSource::Classifier),
            },
            FX.now_ms,
        )
        .unwrap();
    dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
    store
        .record_outcome(
            send.id(),
            &Outcome::Completed {
                provider_ref: Some(secrets[3].clone()),
            },
            FX.now_ms,
        )
        .unwrap();

    let dump = audit_dump(&store);
    let history = format!("{:?}", store.history(usize::MAX).unwrap());
    assert!(!dump.is_empty());
    for text in [&dump, &history] {
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "{secret} leaked");
        }
        assert!(!text.contains(&FX.secret_marker), "a secret leaked");
    }
}

#[test]
fn operations_history_reads_as_plain_sentences() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    for (n, said) in FX.history.iter().enumerate() {
        let operation = op(&format!("op-{n}"), &said.operation);
        store
            .record_decision(
                &operation,
                &Event {
                    kind: said.kind,
                    category: category(&operation),
                    source: said.source,
                    verdict: said.verdict,
                    reason: None,
                    check: said.check,
                },
                FX.now_ms,
            )
            .unwrap();
        let latest = &store.history(1).unwrap()[0];
        assert_eq!(latest.summary, said.text);
        assert_eq!(
            latest.added_by_evy,
            said.check == Some(CheckSource::Classifier)
        );
        assert_eq!(latest.kind, said.kind.map(approval_kind));
        assert_eq!(latest.outcome, said.verdict.outcome());
    }
    assert_eq!(
        store.history(usize::MAX).unwrap().len(),
        FX.history.len().min(settings().limits.history_rows)
    );
}

#[test]
fn operations_history_names_only_categories_evy_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let id = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    assert!(store.revoke(&id, FX.now_ms).unwrap());
    let write = |category: &str| {
        store
            .lock()
            .execute("UPDATE audit SET category = ?1", [category])
            .unwrap()
    };
    let unknown = &PERMISSIONS.vocabulary.unknown_category;
    write(unknown);
    let subject = &PERMISSION_STORE.history.subjects[unknown];
    assert!(store.history(1).unwrap()[0].summary.contains(subject));
    write("borrowed");
    let error = store.history(1).unwrap_err().to_string();
    assert!(error.contains("category"), "{error}");
    assert!(!error.contains("borrowed"), "{error}");
}

#[test]
fn operations_pruning_keeps_duplicate_prevention() {
    let tmp = tempfile::tempdir().unwrap();
    let mut limited = settings();
    limited.limits.audit_rows = FX.audit_rows;
    let store =
        PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &limited).unwrap();
    let send = op("send-1", "send");
    dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
    store
        .record_outcome(
            send.id(),
            &Outcome::Completed { provider_ref: None },
            FX.now_ms,
        )
        .unwrap();
    // Three events (allowed, dispatched, completed): only the newest two are kept.
    assert_eq!(store.history(usize::MAX).unwrap().len(), FX.audit_rows);
    store.prune_audit(i64::MAX).unwrap();
    assert!(store.history(usize::MAX).unwrap().is_empty());
    assert_eq!(
        code(dispatch(
            &store,
            &send,
            &[(Kind::Action, prompt())],
            FX.now_ms
        )),
        Code::AlreadyDispatched
    );
}

#[test]
fn operations_unavailable_storage_pauses_protected_work() {
    let tmp = tempfile::tempdir().unwrap();
    let mut impatient = settings();
    impatient.busy_timeout = Duration::ZERO;
    let store =
        PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &impatient).unwrap();
    let send = op("send-1", "send");
    let authority = [(Kind::Action, prompt())];

    let blocker = Connection::open(store.path()).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(matches!(
        dispatch(&store, &send, &authority, FX.now_ms),
        Err(Refusal::Unavailable(_))
    ));
    assert!(matches!(
        store.grant(&new_grant("email_access"), FX.now_ms),
        Err(Refusal::Unavailable(_))
    ));
    assert!(store.recover(FX.now_ms).is_err());
    blocker.execute_batch("ROLLBACK").unwrap();

    assert_eq!(store.state(send.id()).unwrap(), None);
    assert!(dispatch(&store, &send, &authority, FX.now_ms).is_ok());
}

/// An operation that needed both checks is named by the one for its effect, and its dispatch by what
/// covered that check.
#[test]
fn operations_dispatch_is_recorded_under_the_check_for_its_effect() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let authority = [
        (Kind::Access, prompt()),
        (Kind::Action, Authority::OwnerRequest),
    ];
    for (operation, expected) in [
        (op("read-1", "inbox_read"), (Kind::Access, Source::Prompt)),
        (op("send-1", "send"), (Kind::Action, Source::OwnerRequest)),
    ] {
        dispatch(&store, &operation, &authority, FX.now_ms).unwrap();
        let (kind, source): (String, String) = (store.lock())
            .query_row(
                "SELECT kind, source FROM audit WHERE operation = ?1 AND outcome = ?2",
                params![operation.id(), word(&AuditOutcome::Dispatched)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((kind, source), (word(&expected.0), word(&expected.1)));
    }
}

#[test]
fn operations_denial_names_who_prohibited_it() {
    let category = category(&op("send-1", "send"));
    for (reason, source) in [
        (Reason::OwnerProhibited, Source::OwnerRequest),
        (Reason::ScheduledMutation, Source::Policy),
    ] {
        let event = Event::denied(category.clone(), AuditReason::Policy(reason));
        assert_eq!(event.source, source, "{reason:?}");
        assert_eq!(event.verdict, Verdict::Denied);
    }
}
