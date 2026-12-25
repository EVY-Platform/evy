//! What the permission route decides: when it asks, and what grants and requests cover.

use super::approval_models::{NoScore, approval_timeout, failing_classifier, next_call};
use super::*;

/// A policy reason's word in the audit (`vocabulary.reasons` in `config/contracts/permissions.json`).
fn policy_reason(name: &str) -> &'static str {
    static WORDS: LazyLock<Value> = LazyLock::new(|| {
        let permissions: Value = serde_json::from_str(include_str!(
            "../../../../config/contracts/permissions.json"
        ))
        .unwrap();
        permissions["vocabulary"]["reasons"].clone()
    });
    WORDS
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|word| *word == name)
        .unwrap_or_else(|| panic!("no policy reason {name}"))
}

#[tokio::test]
async fn approval_ordinary_research_asks_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for name in [
        "workspace_write",
        "workspace_read",
        "workspace_list",
        "public_page",
        "outside_read",
    ] {
        let reply = hook.run(name, call(name)).await;
        assert!(reply.get("arguments").is_none(), "{name}: {reply}");
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_pi_replacements_require_one_decision_each() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let mut write = call("workspace_write").clone();
    // The file exists: EVY reads it, so a write replaces something.
    let existing = publish_fake_write(&fixture.fakes.pi, &write);
    for tool in ["write", "edit"] {
        write["tool"] = json!(tool);
        let waiting = hook.ask(tool, &write);
        let question = host.questions(1).await;
        assert_eq!(question.kind, ApprovalKind::Action);
        assert!(question.question.contains("plan.txt"));
        assert!(question.remembers.is_none());
        assert!(!decisions(&question).contains(&OwnerDecision::Remember));
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().unwrap();
        assert!(allowed(&reply));
        assert!(hook.report(&reply).await.is_some());
        assert!(hook.report(&reply).await.is_none());
    }
    // A file that changes while the owner decides is not written.
    write["tool"] = json!("write");
    let waiting = hook.ask("changed", &write);
    let question = host.questions(1).await;
    std::fs::write(&existing, FX.approvals.changed_content.as_bytes()).unwrap();
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("changed")), "{reply}");
    // Neither is a link that points at another file by then.
    let folder = existing.parent().unwrap();
    let (other, link) = (folder.join("other"), folder.join("link"));
    std::fs::copy(&existing, &other).unwrap();
    std::os::unix::fs::symlink(&existing, &link).unwrap();
    write["arguments"]["path"] = json!(link.display().to_string());
    let waiting = hook.ask("swapped", &write);
    let question = host.questions(1).await;
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("changed")), "{reply}");
    assert!(host.snap().grants.is_empty());
    let audit = permission_records(&fixture.dir).audit().unwrap();
    let ended = |outcome: &str| audit.iter().filter(|row| row.outcome == outcome).count();
    assert_eq!(ended("completed"), 2);
    assert_eq!(ended("failed"), 2, "the refused writes");
    assert!(
        !audit.is_empty() && audit.iter().all(|row| !row.outside),
        "{audit:?}"
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_sensitive_read_asks_once_and_the_answer_decides_it() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("mail_page");

    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    assert_eq!(question.conversation_id, chat);
    assert!(!question.scheduled);
    assert_eq!(
        decisions(&question),
        [
            OwnerDecision::Approve,
            OwnerDecision::Remember,
            OwnerDecision::Decline
        ]
    );
    assert!(question.remembers.is_some());
    assert!(!question.question.is_empty() && !question.effect.is_empty());
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("no question", |s| s.pending_approvals.is_empty())
        .await;

    // Approve counted once: the same read asks again, and Decline denies it.
    let waiting = hook.ask("second", page);
    let again = host.questions(1).await;
    assert_ne!(again.request, question.request);
    host.answer(&again, OwnerDecision::Decline);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("declined")), "{reply}");
    assert!(host.snap().grants.is_empty());

    let rows = host.permissions().await;
    assert!(!rows.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_slow_history_read_does_not_block_stop() {
    let held = Gate::new();
    let (_fixture, mut host) = approval_host(Opts {
        hooks: held.hooks(),
        ..Opts::default()
    })
    .await;
    let (chat, _) = host.streaming(&FX.approvals.prompt).await;
    let history = host.ask_permissions();
    held.wait_held().await;
    assert!(host.stop(&chat).await.cancelled);
    held.release_one();
    answered("permission history", history)
        .await
        .unwrap()
        .unwrap();
    host.shutdown().await;
}

#[tokio::test]
async fn approval_remembered_grants_cover_the_same_step_until_revoked() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");

    // Remembering the access and then declining the action saves nothing.
    let waiting = hook.ask("declined", form);
    let access = host.questions(1).await;
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    host.answer(&action, OwnerDecision::Decline);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("declined")), "{reply}");
    assert!(host.snap().grants.is_empty());

    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    assert_eq!(
        (access.kind, access.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::Medium)
    );
    assert!(decisions(&action).contains(&OwnerDecision::Remember));
    host.answer(&action, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().grants.is_empty(), "saved once the step ran");
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("two saved grants", |s| s.grants.len() == 2)
        .await;

    let covered = hook.check("second", form).await;
    assert!(allowed(&covered), "{covered}");
    assert!(host.snap().pending_approvals.is_empty());

    let grants = host.snap().grants;
    let (first, second) = (&grants[0].id, &grants[1].id);
    let fault = WriteFault::on(
        &DataLayout::new(&fixture.dir).permissions_db(),
        "grants",
        &[Write::UpdateOf("revoked_at_ms")],
    );
    assert_eq!(
        host.revoke(first).await,
        RevokeOutcome::Failed {
            message: APPROVAL_TEXT["revoke_failed"].as_str().unwrap().to_owned(),
        }
    );
    assert_eq!(host.snap().grants, grants);
    drop(fault);

    // The write succeeds, but the other row cannot be decoded on refresh.
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).permissions_db()).unwrap();
    db.execute(
        "UPDATE grants SET account_label=CAST(x'80' AS TEXT) WHERE id=?1",
        [second],
    )
    .unwrap();
    assert_eq!(
        host.revoke(first).await,
        RevokeOutcome::RefreshFailed {
            message: APPROVAL_TEXT["refresh_failed"].as_str().unwrap().to_owned(),
        }
    );
    host.wait_logged("reading the saved permissions: ").await;
    host.wait_snap("only the confirmed withdrawal disappears", |s| {
        s.grants == grants[1..]
    })
    .await;
    let unread = hook.check("unread", form).await;
    assert!(denied(&unread, reason("store_unavailable")), "{unread}");
    host.wait_logged("reading the saved permissions for operation ")
        .await;
    db.execute("UPDATE grants SET account_label=NULL WHERE id=?1", [second])
        .unwrap();
    assert_eq!(host.revoke(first).await, RevokeOutcome::Absent);
    assert_eq!(host.revoke(second).await, RevokeOutcome::Revoked);
    host.wait_snap("no saved grants", |s| s.grants.is_empty())
        .await;
    // With the grants gone, the same step asks again.
    let waiting = hook.ask("third", form);
    host.questions(1).await;
    assert!(host.stop(&chat).await.cancelled);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("cancelled")), "{reply}");
    host.shutdown().await;
}

/// A saved grant EVY could not have written makes the store unavailable: a protected step is
/// neither asked about nor dispatched, and routine work runs without a record.
#[tokio::test]
async fn approval_an_unreadable_grant_pauses_protected_steps_only() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("mail_page");
    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    let saved = host
        .wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await
        .grants;

    let path = DataLayout::new(&fixture.dir).permissions_db();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute("UPDATE grants SET kind = '' WHERE id = ?1", [&saved[0].id])
        .unwrap();
    let recorded = || -> i64 {
        db.query_row("SELECT COUNT(*) FROM operations", [], |row| row.get(0))
            .unwrap()
    };
    let before = recorded();
    let protected = hook.check("protected", page).await;
    assert!(
        denied(&protected, reason("store_unavailable")),
        "{protected}"
    );
    host.wait_logged("reading the saved permissions for operation ")
        .await;
    assert!(host.snap().pending_approvals.is_empty());

    let routine = hook.check("routine", call("workspace_write")).await;
    assert!(allowed(&routine), "{routine}");
    assert!(hook.report(&routine).await.is_some());
    assert_eq!(recorded(), before);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A grant I withdraw while another question of the step waits no longer covers it: the store
/// refuses the commit, and the log says why.
#[tokio::test]
async fn approval_a_grant_withdrawn_while_a_question_waits_refuses_the_step() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");
    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    host.answer(&action, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(hook.report(&reply).await.is_some());
    let grants = (host.wait_snap("one saved grant", |s| s.grants.len() == 1))
        .await
        .grants;

    let waiting = hook.ask("second", form);
    let action = host.questions(1).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    assert_eq!(host.revoke(&grants[0].id).await, RevokeOutcome::Revoked);
    host.answer(&action, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, "grant_revoked"), "{reply}");
    host.wait_logged(" refused: grant_revoked").await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A grant given on a page holds for that page's site, as one given in any other account: the
/// same site again, by another path, asks nothing; another site, or another port, asks again.
#[tokio::test]
async fn approval_a_page_grant_holds_for_its_site_only() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("taxly_page");
    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    assert!(decisions(&question).contains(&OwnerDecision::Remember));
    let site = url::Url::parse(page["arguments"]["url"].as_str().unwrap()).unwrap();
    assert!(
        question.question.contains(site.host_str().unwrap()),
        "{question:?}"
    );
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply));
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;
    assert!(allowed(&hook.check("same", page).await));
    assert!(allowed(
        &hook.check("same-site", call("taxly_other_path")).await
    ));
    assert!(host.snap().pending_approvals.is_empty());

    for other in ["tax_page", "taxly_other_port"] {
        let waiting = hook.ask(other, call(other));
        let question = host.questions(1).await;
        assert_eq!(question.risk, ApprovalRisk::Medium, "{other}");
        host.answer(&question, OwnerDecision::Decline);
        assert!(
            denied(&waiting.await.unwrap().unwrap(), reason("declined")),
            "{other}"
        );
    }
    assert_eq!(host.snap().grants.len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// What a page is about decides its step, by the decision table: an ordinary page asks nothing;
/// reading a bank page asks for access each time and never saves a grant; acting on it asks for
/// the action too (a click sends what is on the page, so it asks for both; hovering only acts);
/// a password page asks as well. Each site is named once.
#[tokio::test]
async fn approval_page_subjects_decide_browser_steps() {
    let (scripted, asked) = scripted_pages();
    let opts = Opts {
        pages: Some(scripted),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("public", call("public_page")).await;
    hook.run("public-again", call("public_page")).await;
    assert!(host.snap().pending_approvals.is_empty());

    for attempt in ["first", "second"] {
        let waiting = hook.ask(attempt, call("bank_page"));
        let question = host.questions(1).await;
        assert_eq!(
            (question.kind, question.risk),
            (ApprovalKind::Access, ApprovalRisk::High),
            "{attempt}"
        );
        assert_eq!(
            decisions(&question),
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        assert!(question.remembers.is_none());
        // A choice that was not offered changes nothing: the question stays open.
        host.answer(&question, OwnerDecision::Remember);
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().expect("an answer");
        assert!(allowed(&reply), "{reply}");
        host.wait_snap("no question", |s| s.pending_approvals.is_empty())
            .await;
    }
    assert!(host.snap().grants.is_empty());

    hook.list_pages("list").await;
    let waiting = hook.ask("click", call("bank_click"));
    let access = host.questions(1).await;
    assert_eq!(
        (access.kind, access.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    // The second click names a question that is gone: the action question stays open.
    host.answer(&access, OwnerDecision::Approve);
    host.answer(&access, OwnerDecision::Approve);
    let action = host.next_question(&access).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::High)
    );
    host.answer(&action, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    let waiting = hook.ask("hover", call("bank_hover"));
    let action = host.questions(1).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::High)
    );
    host.answer(&action, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));

    let waiting = hook.ask("vault", call("vault_page"));
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.snap().grants.is_empty());

    let asked = asked.lock().unwrap().clone();
    let mut sites = asked.clone();
    sites.sort();
    sites.dedup();
    assert_eq!(asked.len(), sites.len(), "{asked:?}");
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

fn unestablished_rows(dir: &Path) -> usize {
    let reason = policy_reason("unestablished_resource");
    (permission_records(dir).audit().unwrap().iter())
        .filter(|line| line.reason.as_deref() == Some(reason))
        .count()
}

/// How often the scripted namer was asked about the site of the call `name`.
fn times_asked(asked: &Mutex<Vec<String>>, name: &str) -> usize {
    let url = url::Url::parse(call(name)["arguments"]["url"].as_str().unwrap()).unwrap();
    let site = url.host_str().unwrap();
    let asked = asked.lock().unwrap();
    asked.iter().filter(|name| name.as_str() == site).count()
}

/// The model fails, answers with a word it may not use, does not answer in time, or is not there: no
/// step runs on a page it could not name. The log says whether the model or its answer was at fault.
#[tokio::test]
async fn a_page_naming_failure_is_retried_then_stops_the_task() {
    let no_answer = "the model did not answer";
    for (name, cause) in [
        ("unnamed_page", no_answer),
        ("malformed_page", "what the check needs cannot be used"),
        ("slow_page", no_answer),
    ] {
        let (pages, asked) = scripted_pages();
        let opts = Opts {
            pages: Some(pages),
            ..short_approvals()
        };
        let (fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let next = host.queue_next().await;
        let refused = hook.ask(name, call(name));
        host.ended_unchecked(&fixture, &chat, "page", vec![refused], next)
            .await;
        host.wait_logged(cause).await;
        assert_eq!(times_asked(&asked, name), 2, "{name}");
        // A failure is not kept: the next task asks again.
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let next = host.queue_next().await;
        let refused = hook.ask(name, call(name));
        host.ended_unchecked(&fixture, &chat, "page", vec![refused], next)
            .await;
        assert_eq!(times_asked(&asked, name), 4, "{name}");
        host.shutdown().await;
    }

    let opts = Opts {
        pages: None,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let refused = hook.ask("bank", call("bank_page"));
    host.ended_unchecked(&fixture, &chat, "page", vec![refused], next)
        .await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_second_naming_that_cannot_end_in_time_is_not_started() {
    let (started, mut names) = mpsc::unbounded_channel();
    let opts = Opts {
        pages: Some(Arc::new(move |_address, _title| {
            let (reply, answer) = oneshot::channel::<String>();
            started.send(reply).unwrap();
            Box::pin(async move { answer.await.ok() })
        })),
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("page", call("public_page"));
    let first = next_call(&mut names).await;
    let left = FX.approvals.short.page_subject_timeout_ms;
    host.clock
        .advance(approval_timeout().checked_sub(left).unwrap());
    drop(first);
    host.ended_unchecked(&fixture, &chat, "page_in_time", vec![held], next)
        .await;
    assert!(names.try_recv().is_err(), "asked again");
    host.shutdown().await;
}

/// The page opens once the second try names it, and nothing is said of the first.
#[tokio::test]
async fn a_page_named_at_the_second_try_shows_no_failure() {
    let tries = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&tries);
    let opts = Opts {
        pages: Some(Arc::new(move |_address, _title| {
            let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(std::future::ready((!first).then(|| "travel".to_owned())))
        })),
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("page", call("public_page")).await;
    hook.run("again", call("public_page")).await;
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    assert_eq!(unestablished_rows(&fixture.dir), 0);
}

#[tokio::test]
async fn an_unknown_page_that_needs_no_permission_opens() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("named_unknown", call("unknown_page")).await;
    // EVY knows no page of this id.
    hook.run("no_address", call("lost_page_hover")).await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    assert_eq!(unestablished_rows(&fixture.dir), 2);
}

/// The classifier flags every step, so each needs my permission.
fn flagged() -> Opts {
    Opts {
        classifier: scripted_classifier("flags_action"),
        ..Opts::default()
    }
}

#[tokio::test]
async fn an_unknown_page_is_asked_about_by_its_address() {
    let (_fixture, mut host) = approval_host(flagged()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let words = &APPROVAL_TEXT["questions"];
    let by_address = words["unknown_page"]["question"].as_str().unwrap();
    let address = call("unknown_page")["arguments"]["url"].as_str().unwrap();
    let by_address = fill(by_address, &[("address", address)]);
    assert!(by_address.contains(address));
    let unknown_address = words["unknown_address"]["question"].as_str().unwrap();
    for (name, asks) in [
        ("unknown_page", by_address.as_str()),
        ("lost_page_hover", unknown_address),
    ] {
        let waiting = hook.ask(name, call(name));
        let question = host.questions(1).await;
        assert_eq!(question.question, asks);
        assert_eq!(
            decisions(&question),
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        host.answer(&question, OwnerDecision::Approve);
        assert!(allowed(&waiting.await.unwrap().unwrap()), "{name}");
        host.wait_snap("no question", |s| s.pending_approvals.is_empty())
            .await;
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A step on a page EVY has no address of has the same facts as a command, as far as a saved
/// permission can tell: the one I gave the command is not about it.
#[tokio::test]
async fn an_unknown_page_matches_no_saved_permission_to_allow_or_refuse() {
    let (_fixture, mut host) = approval_host(flagged()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("command", call("command"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;
    hook.run("command-again", call("command")).await;

    let waiting = hook.ask("hover", call("lost_page_hover"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert_eq!(host.snap().grants.len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A command asks only what the resource it touches needs. In the workspace, outside it and
/// behind shell syntax, an ordinary command runs without a question and saves nothing; the
/// audit records the ones whose resource EVY could not establish.
#[tokio::test]
async fn approval_shell_commands_ask_only_what_they_touch_needs() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for name in [
        "command",
        "workspace_list",
        "outside_command",
        "command_with_syntax",
    ] {
        hook.run(name, call(name)).await;
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    let rows = host.permissions().await;
    assert!(
        rows.iter()
            .all(|row| row.outcome != AuditOutcome::Requested),
        "{rows:?}"
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    // `ls -la notes` stays in the workspace; the redirect, the outside path and the pipe do not
    // establish what they touch.
    assert_eq!(unestablished_rows(&fixture.dir), 3);
}

/// A bank page asks even when I asked for it: a high-risk step is always confirmed, each time,
/// and nothing is remembered. The allow covers exactly that call, once: the same call id is not
/// checked again, and its report is recorded once, also after the turn.
#[tokio::test]
async fn approval_a_bank_page_asks_even_when_requested() {
    let opts = Opts {
        intent: scripted_intent(),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["bank"]).await;
    let page = call("bank_page");

    let waiting = hook.ask("open", page);
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    assert!(question.remembers.is_none());
    assert!(!decisions(&question).contains(&OwnerDecision::Remember));
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    let changed = json!({"tool": page["tool"], "arguments": FX.approvals.changed_arguments});
    for again in [page, &changed] {
        let repeated = hook.check("open", again).await;
        assert!(denied(&repeated, reason("repeated_call")), "{repeated}");
    }

    let waiting = hook.ask("open-again", page);
    let question = host.questions(1).await;
    assert_eq!(question.risk, ApprovalRisk::High);
    assert!(host.stop(&chat).await.cancelled);
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    // The outcome of the dispatched read is still recorded after the turn, once; a key EVY did
    // not issue is not.
    assert!(hook.report(&reply).await.is_some());
    assert!(hook.report(&reply).await.is_none());
    let forged = json!({"operation": WIRE["report"]["operation"]});
    assert!(hook.report(&forged).await.is_none());
    host.shutdown().await;
}

/// When my own request names the site, reading that page needs no question, as for any other
/// route: once, below high risk. Another site of the same kind is not the one I named.
#[tokio::test]
async fn approval_a_request_naming_the_site_covers_its_page() {
    let opts = Opts {
        intent: scripted_intent(),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["taxes"]).await;
    hook.run("check", call("taxly_page")).await;
    assert!(host.snap().pending_approvals.is_empty());

    let waiting = hook.ask("other", call("tax_page"));
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.snap().grants.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Pages are learned from listings in the order their calls were allowed. A
/// listing of an earlier call that arrives late does not replace what a later one taught, even
/// when the later one taught that no page is known.
#[tokio::test]
async fn approval_a_late_listing_does_not_replace_a_newer_one() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let outcome = &WIRE["report"]["outcome"];
    let earlier = hook.check("earlier", call("list_pages")).await;
    let later = hook.check("later", call("list_pages")).await;
    assert!(allowed(&earlier) && allowed(&later));
    let unknown = FAKE.replies.echo(&FX.prompts.greeting);
    assert!(
        hook.report_with(&later, outcome, Some(&unknown))
            .await
            .is_some()
    );
    let open = FX.approvals.open_pages.to_string();
    assert!(
        hook.report_with(&earlier, outcome, Some(&open))
            .await
            .is_some()
    );
    // With the mail page known, sending its form would ask; with no page known, it does not.
    assert!(allowed(&hook.check("send", call("mail_send")).await));
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Only a listing's own report says which pages are open. Allowing a listing
/// (a navigation lists the pages too) leaves no page known until its report; another call's
/// report teaches nothing, and a listing whose report is lost or cut leaves no page known.
#[tokio::test]
async fn approval_only_a_listings_own_report_says_which_pages_are_open() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let outcome = &WIRE["report"]["outcome"];
    let open = FX.approvals.open_pages.to_string();
    let send = call("mail_send");
    // Sending the mail form asks only while its page is known.
    let unknown =
        |reply: &Value, host: &Host| allowed(reply) && host.snap().pending_approvals.is_empty();

    hook.list_pages("list").await;
    let navigation = hook.check("navigate", call("public_page")).await;
    assert!(allowed(&navigation), "{navigation}");
    hook.run("read", call("workspace_read")).await;
    assert!(unknown(&hook.check("unknown", send).await, &host));
    let listed = hook.report_with(&navigation, outcome, Some(&open)).await;
    assert!(listed.is_some());
    let waiting = hook.ask("known", send);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));

    let lost = hook.check("lost", call("list_pages")).await;
    assert!(allowed(&lost), "{lost}");
    assert!(unknown(&hook.check("after-lost", send).await, &host));
    let cut = hook.check("cut", call("list_pages")).await;
    assert!(allowed(&cut), "{cut}");
    let reported = hook
        .send(json!({
            "verb": WIRE["report"]["verb"],
            "operation": cut["operation"],
            "outcome": outcome,
            "result": open,
            "truncated": true,
        }))
        .await;
    assert!(reported.is_some());
    assert!(unknown(&hook.check("after-cut", send).await, &host));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_tool_of_a_group_i_turned_off_is_still_refused() {
    let settings = evy_host::config::Settings::defaults()
        .with_native_tools(RuntimeKind::Pi, &FX.rollback.browser_only)
        .unwrap();
    let opts = Opts {
        settings: Some(settings),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for name in ["workspace_read", "command"] {
        let reply = hook.check(name, call(name)).await;
        assert!(denied(&reply, reason("not_enabled")), "{name}: {reply}");
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Its question comes only once my request is read, and what I forbade refuses it.
#[tokio::test]
async fn a_tool_evy_does_not_know_is_scored_and_waits_for_the_reading() {
    let forbidden = &FX.approvals.intents["prohibited_taxes"];
    let allowed_all = &FX.approvals.intents["taxes"];
    for (case, asks) in [(allowed_all, true), (forbidden, false)] {
        let (started, mut readings) = mpsc::unbounded_channel();
        let scored = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&scored);
        let opts = Opts {
            intent: Arc::new(move |_| {
                let (reply, answer) = oneshot::channel::<String>();
                started.send(reply).unwrap();
                Box::pin(async move { answer.await.ok() })
            }),
            classifier: TestClassifier::Scripted(Arc::new(move |_inputs| {
                counter.fetch_add(1, Ordering::SeqCst);
                let clears = FX.approvals.predictions["clears"].to_string();
                Box::pin(std::future::ready(Some(clears)))
            })),
            ..Opts::default()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming_request(case).await;
        let waiting = hook.ask("unknown", call("unknown_tool"));
        let reading = next_call(&mut readings).await;
        wait_until("the step is scored", || scored.load(Ordering::SeqCst) == 1).await;
        let snaps = host.snapshot.clone();
        waits::never("decided before the reading", || {
            waiting.is_finished() || !snaps.borrow().pending_approvals.is_empty()
        })
        .await;
        reading.send(case.candidates.to_string()).unwrap();
        if asks {
            let question = host.questions(1).await;
            host.answer(&question, OwnerDecision::Decline);
            assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        } else {
            let reply = waiting.await.unwrap().unwrap();
            let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
            assert!(denied(&reply, deny), "{reply}");
            assert!(host.snap().pending_approvals.is_empty());
        }
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// The step's score is clear and I saved a permission, and still only my yes to this one call runs it.
#[tokio::test]
async fn a_tool_evy_does_not_know_is_asked_about_every_time() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("taxes", call("taxly_page"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;

    let unknown = call("unknown_tool");
    let tool = unknown["tool"].as_str().unwrap();
    let words = APPROVAL_TEXT["questions"]["unknown_tool"]["question"]
        .as_str()
        .unwrap();
    let asks = fill(words, &[("runtime", "Pi"), ("tool", tool)]);
    for id in ["first", "second"] {
        let waiting = hook.ask(id, unknown);
        let question = host.questions(1).await;
        assert_eq!(question.question, asks);
        assert!(question.details.contains(tool));
        assert_eq!(
            decisions(&question),
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        assert!(!waiting.is_finished(), "{id} ran before my yes");
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().unwrap();
        assert!(allowed(&reply), "{id}: {reply}");
        assert!(hook.report(&reply).await.is_some());
    }
    assert_eq!(host.snap().grants.len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_tool_evy_does_not_know_is_refused_when_its_score_fails() {
    let (classifier, calls) = failing_classifier(NoScore::Failed);
    let opts = Opts {
        classifier,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let next = host.queue_next().await;
    let held = hook.ask("unknown", call("unknown_tool"));
    host.ended_unchecked(&fixture, &chat, "score", vec![held], next)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    host.shutdown().await;
}

#[tokio::test]
async fn a_scheduled_task_is_refused_a_tool_evy_does_not_know() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    let reply = hook.check("unknown", call("unknown_tool")).await;
    let why = reply["reason"].as_str().unwrap();
    assert!(!allowed(&reply) && why.contains(policy_reason("unresolved_action")));
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    host.wait_event(|e| is_turn_end(e, &chat)).await;
    host.shutdown().await;
}
