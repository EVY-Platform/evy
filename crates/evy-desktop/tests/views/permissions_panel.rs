//! The permissions the owner granted and the history of what was decided.

use evy_desktop::app_view::AppView;
use evy_host::api::{AuditOutcome, AuditView, Command, Event, GrantView, RevokeOutcome};
use gpui::{Entity, TestAppContext, VisualTestContext};

use crate::fixture::ap;
use crate::harness::{
    click, disabled, has, label, open_app, ready_snapshot, replying_in_trip, rows, summary,
};
use crate::history_support::Asked;

fn grants() -> Vec<GrantView> {
    ap().grants
        .iter()
        .map(|g| GrantView {
            id: g.id.clone(),
            kind: g.kind,
            category: g.category.clone(),
            account: g.account.clone(),
            scope: g.scope.clone(),
            granted_at_ms: g.granted_at_ms,
            expires_at_ms: g.expires_at_ms,
        })
        .collect()
}

fn history() -> Vec<AuditView> {
    ap().history
        .iter()
        .map(|h| AuditView {
            ts_ms: h.ts_ms,
            kind: h.kind,
            category: h.category.clone(),
            outcome: h.outcome,
            summary: h.summary.clone(),
            added_by_evy: h.added_by_evy,
        })
        .collect()
}

#[gpui::test]
fn approval_grants_are_listed_in_plain_words_and_revoked_once(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let before = rows(&app, cx);
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    assert!(!has(cx, "permissions"));
    click(cx, "toggle-permissions");
    assert!(app.read_with(cx, |a, cx| a.chat().read(cx).permissions_open()));
    let all = grants();
    // Plain words from the fixture, not the renderer's formatter (a swapped label would still
    // be unique and would still match that formatter).
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can take email actions · alice@example.com")
    );
    assert_eq!(all[0].account.as_deref(), Some("alice@example.com"));
    assert_eq!(
        label(cx, "grant-1").as_deref(),
        Some("EVY can see documents · Trip planning folder")
    );
    assert_eq!(all[1].scope.as_deref(), Some("Trip planning folder"));

    let revoke = format!("revoke-{}", all[0].id);
    click(cx, &revoke);
    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: all[0].id.clone()
        }]
    );
    assert!(disabled(cx, &revoke));
    let remaining = all[1..].to_vec();
    fx.set_snapshot(move |s| s.grants = remaining);
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can see documents · Trip planning folder")
    );
    assert_eq!(rows(&app, cx), before, "never added to the transcript");
    click(cx, "close-permissions");
    assert!(!has(cx, "permissions"));
}

#[gpui::test]
fn approval_history_tells_declined_completed_and_uncertain_apart(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    replying_in_trip(&app, cx, &mut fx);
    let before = rows(&app, cx);
    click(cx, "toggle-permissions");
    let lines = history();
    fx.history.set_permissions(lines.clone());
    fx.history.take_asked();
    click(cx, "show-history");
    assert_eq!(fx.history.take_asked(), vec![Asked::Permissions]);
    assert!(fx.commands().is_empty());
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .chat()
            .read(cx)
            .permission_history()
            .map(<[AuditView]>::to_vec)),
        Some(lines.clone())
    );
    assert_eq!(
        lines.iter().map(|l| l.outcome).collect::<Vec<_>>(),
        vec![
            AuditOutcome::Denied,
            AuditOutcome::Completed,
            AuditOutcome::Unknown
        ]
    );
    let expected = [
        format!("Declined: {}", lines[0].summary),
        format!("Done: {}", lines[1].summary),
        format!("Not sure it happened: {}", lines[2].summary),
    ];
    for (i, expected) in expected.iter().enumerate() {
        assert_eq!(
            label(cx, &format!("history-{i}")).as_deref(),
            Some(expected.as_str()),
            "outcome {i}"
        );
        assert_eq!(
            has(cx, &format!("history-{i}-added")),
            lines[i].added_by_evy,
            "outcome {i}"
        );
    }
    assert!(lines.iter().any(|l| l.added_by_evy));
    assert_eq!(rows(&app, cx), before, "never added to the transcript");
    assert!(
        !summary(&rows(&app, cx))
            .iter()
            .any(|r| lines.iter().any(|l| r.contains(&l.summary)))
    );
}

fn shown_history(app: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<Vec<AuditView>> {
    app.read_with(cx, |a, cx| {
        a.chat()
            .read(cx)
            .permission_history()
            .map(<[AuditView]>::to_vec)
    })
}

#[gpui::test]
fn approval_revoke_failure_can_be_retried(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    click(cx, "toggle-permissions");
    let grant = grants()[0].id.clone();
    let revoke = format!("revoke-{grant}");
    let error = format!("revoke-error-{grant}");
    click(cx, &revoke);
    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: grant.clone()
        }]
    );
    assert!(disabled(cx, &revoke));

    fx.send(Event::GrantRevoked {
        grant: grant.clone(),
        outcome: RevokeOutcome::Failed {
            message: "The write failed.".to_owned(),
        },
    });
    cx.run_until_parked();
    assert!(!disabled(cx, &revoke), "a failed write can be retried");
    assert_eq!(
        label(cx, "grant-0").as_deref(),
        Some("EVY can take email actions · alice@example.com"),
        "the grant stays until a snapshot drops it"
    );
    assert_eq!(label(cx, &error).as_deref(), Some("The write failed."));

    click(cx, &revoke);
    assert_eq!(
        fx.commands(),
        vec![Command::RevokeGrant {
            grant: grant.clone()
        }]
    );
    fx.send(Event::GrantRevoked {
        grant,
        outcome: RevokeOutcome::Revoked,
    });
    cx.run_until_parked();
    assert!(!disabled(cx, &revoke));
    assert!(!has(cx, &error));
    assert!(has(cx, &revoke), "removal waits for the snapshot");
    let remaining: Vec<_> = grants().into_iter().skip(1).collect();
    fx.set_snapshot(move |s| s.grants = remaining);
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
}

#[gpui::test]
fn approval_revoke_refresh_failure_says_the_withdrawal_committed(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    fx.set_snapshot(|s| s.grants = grants());
    cx.run_until_parked();
    click(cx, "toggle-permissions");
    let grant = grants()[0].id.clone();
    let revoke = format!("revoke-{grant}");
    click(cx, &revoke);
    let _ = fx.commands();
    fx.send(Event::GrantRevoked {
        grant: grant.clone(),
        outcome: RevokeOutcome::RefreshFailed {
            message: "The withdrawal succeeded but the list could not refresh.".to_owned(),
        },
    });
    fx.set_snapshot(|s| s.grants.retain(|row| row.id != grant));
    cx.run_until_parked();
    assert!(!has(cx, &revoke));
    assert_eq!(
        label(cx, "grants-refresh-error").as_deref(),
        Some("The withdrawal succeeded but the list could not refresh.")
    );
}

#[gpui::test]
fn approval_history_failure_can_be_retried(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    click(cx, "toggle-permissions");
    fx.history.hold();
    click(cx, "show-history");
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
    fx.history.fail("EVY couldn't load what it has done.");
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), None);
    assert_eq!(
        label(cx, "permission-history-error").as_deref(),
        Some("EVY couldn't load what it has done.")
    );
    assert!(!has(cx, "permission-history-empty"));

    click(cx, "show-history");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), Some(Vec::new()));
    assert_eq!(
        label(cx, "permission-history-empty").as_deref(),
        Some("EVY hasn't asked for anything yet.")
    );
    assert!(!has(cx, "permission-history-error"));
}

#[gpui::test]
fn approval_history_reply_after_reopening_is_ignored(cx: &mut TestAppContext) {
    let (app, cx, fx) = open_app(cx, ready_snapshot());
    click(cx, "toggle-permissions");
    fx.history.hold();
    click(cx, "show-history");
    assert_eq!(fx.history.held(), vec![Asked::Permissions]);
    click(cx, "close-permissions");
    click(cx, "toggle-permissions");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), None);
    assert!(!has(cx, "permission-history-empty"));
    assert!(!has(cx, "permission-history-error"));

    click(cx, "show-history");
    assert_eq!(fx.history.release(), Asked::Permissions);
    cx.run_until_parked();
    assert_eq!(shown_history(&app, cx), Some(Vec::new()));
}
