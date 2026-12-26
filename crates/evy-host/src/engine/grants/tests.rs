use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;

use super::*;
use crate::config::Settings;
use crate::engine::operations::{Authority, Verdict};
use crate::engine::policy::{Coverage, Decision, Facts, Operation, TurnContext, assess, decide};

/// `config/fixtures/host/grants.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fixture {
    pub turn: TurnContext,
    pub operations: BTreeMap<String, Example>,
    pub grants: BTreeMap<String, FixtureGrant>,
    pub now_ms: i64,
    /// How long an answered question stays usable.
    pub answer_ms: i64,
    /// Prefixes each unique fake secret.
    pub secret_marker: String,
    /// The fewest audit events a pruning test keeps.
    pub audit_rows: usize,
    /// How often a revocation races a dispatch.
    pub race_rounds: usize,
    pub corrupt: String,
    pub history: Vec<Said>,
    pub views: Vec<Shown>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Example {
    pub facts: Facts,
    pub parameters: serde_json::Value,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FixtureGrant {
    pub account: Option<String>,
    pub account_label: Option<String>,
    pub category: Category,
    pub kind: Kind,
    pub selector: Option<Selector>,
    pub operation: Option<EffectKind>,
    pub risk: Risk,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Said {
    pub operation: String,
    pub kind: Option<Kind>,
    pub source: Source,
    pub verdict: Verdict,
    pub text: String,
    #[serde(default)]
    pub check: Option<CheckSource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shown {
    pub grant: String,
    pub account: Option<String>,
    pub scope: Option<String>,
}

pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/grants.json"
    ))
    .unwrap()
});

pub(crate) fn settings() -> PermissionSettings {
    Settings::defaults().engine().permissions.clone()
}

pub(crate) fn open(dir: &Path) -> PermissionStore {
    PermissionStore::open(&DataLayout::new(dir), &settings()).unwrap()
}

pub(crate) fn op(id: &str, name: &str) -> Operation {
    let example = &FX.operations[name];
    Operation::new(
        id,
        FX.turn.clone(),
        example.facts.clone(),
        example.parameters.clone(),
    )
    .unwrap()
}

pub(crate) fn new_grant(name: &str) -> NewGrant {
    let g = FX.grants[name].clone();
    NewGrant {
        owner: FX.turn.owner.clone(),
        host: FX.turn.host.clone(),
        account: g.account,
        account_label: g.account_label,
        category: g.category,
        kind: g.kind,
        selector: g.selector,
        operation: g.operation,
        risk: g.risk,
    }
}

fn refused<T: std::fmt::Debug>(result: Result<T, Refusal>) -> Code {
    match result {
        Err(Refusal::Refused(code)) => code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn grants_store_files_are_owner_only_and_retightened() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let layout = DataLayout::new(tmp.path());
    let store = open(tmp.path());
    store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    let files: Vec<_> = (store_files(store.path()).into_iter())
        .filter(|f| f.exists())
        .collect();
    assert!(files.len() > 1, "the WAL side files exist while open");
    for file in &files {
        assert_eq!(mode(file), FILES.private_mode, "{}", file.display());
    }
    assert_eq!(mode(&layout.permissions_dir()), FILES.private_dir_mode);

    let loose = FILES.private_mode | FILES.executable_bits;
    for file in &files {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(loose)).unwrap();
    }
    std::fs::set_permissions(
        layout.permissions_dir(),
        std::fs::Permissions::from_mode(FILES.private_dir_mode | FILES.executable_bits),
    )
    .unwrap();
    drop(store);
    let store = open(tmp.path());
    for file in store_files(store.path()).iter().filter(|f| f.exists()) {
        assert_eq!(mode(file), FILES.private_mode, "{}", file.display());
    }
    assert_eq!(mode(&layout.permissions_dir()), FILES.private_dir_mode);
}

#[cfg(unix)]
#[test]
fn grants_the_store_file_exists_owner_only_before_sqlite_opens_it() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("store");
    create_private_file(&file).unwrap();
    assert_eq!(mode(&file), FILES.private_mode);
}

#[test]
fn grants_a_refusal_names_its_reason() {
    let refused = Refusal::Refused(Code::AuthorityExpired).to_string();
    assert!(
        refused.contains(&word(&Code::AuthorityExpired)),
        "{refused}"
    );
    let broken = StoreUnavailable::from(anyhow::anyhow!("no space left"));
    let unavailable = Refusal::Unavailable(broken).to_string();
    assert!(unavailable.contains("no space left"), "{unavailable}");
}

#[test]
fn grants_a_contract_without_what_the_store_needs_is_refused() {
    type Break = fn(&mut PermissionStoreContract);
    let contract =
        || -> PermissionStoreContract { serde_json::from_str(PERMISSION_STORE_JSON).unwrap() };
    contract().validate().unwrap();
    let broken: [(&str, Break); 4] = [
        ("side files", |c| c.side_files.clear()),
        ("every category", |c| {
            c.history.subjects.pop_first();
        }),
        ("needs a sentence", |c| c.history.sentences.clear()),
        ("subject", |c| {
            "EVY did it.".clone_into(&mut c.history.sentences[0].text);
        }),
    ];
    for (names, breaks) in broken {
        let mut contract = contract();
        breaks(&mut contract);
        let err = format!("{:#}", contract.validate().unwrap_err());
        assert!(err.contains(names), "{names}: {err}");
    }
}

/// A side file that is not there needs no restricting; a file that cannot be restricted is an error.
#[cfg(unix)]
#[test]
fn grants_a_file_that_cannot_be_restricted_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("store");
    tighten(&file).unwrap();
    std::fs::write(&file, "").unwrap();
    let under_a_file = file.join("store");
    let err = tighten(&under_a_file).unwrap_err();
    assert!(
        err.to_string().contains(under_a_file.to_str().unwrap()),
        "{err}"
    );
}

/// `(type, name, sql)` of every object the packaged schema creates.
fn packaged() -> Vec<SchemaObject> {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(PERMISSIONS_SQL).unwrap();
    schema_objects(&conn).unwrap()
}

/// A store file that `alter` changed after the packaged schema was applied is refused, and
/// its bytes stay as they were.
fn assert_refused_untouched(alter: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let layout = DataLayout::new(tmp.path());
    let path = layout.permissions_db();
    create_private_dir(&layout.permissions_dir()).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(PERMISSIONS_SQL).unwrap();
    conn.execute_batch(alter).unwrap();
    drop(conn);
    let before = std::fs::read(&path).unwrap();

    let err = PermissionStore::open(&layout, &settings()).unwrap_err();
    assert!(err.to_string().contains("schema"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn grants_refuse_a_table_with_other_columns() {
    assert_refused_untouched("ALTER TABLE operations DROP COLUMN outside");
}

#[test]
fn grants_refuse_a_store_with_a_missing_table() {
    assert_refused_untouched("DROP TABLE audit");
}

#[test]
fn grants_two_creations_at_once_make_one_schema() {
    for _ in 0..FX.race_rounds {
        let tmp = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(tmp.path());
        create_private_dir(&layout.permissions_dir()).unwrap();
        let path = layout.permissions_db();
        let start = std::sync::Barrier::new(2);
        let created = std::thread::scope(|scope| {
            let creations = [(); 2].map(|()| {
                scope.spawn(|| {
                    start.wait();
                    PermissionStore::create_at(&path, &settings())
                })
            });
            creations.map(|creation| creation.join().unwrap())
        });
        assert_eq!(created.iter().filter(|made| made.is_ok()).count(), 1);
        drop(created);
        let store = PermissionStore::open_existing_at(&path, &settings()).unwrap();
        assert_eq!(schema_objects(&store.lock()).unwrap(), packaged());
    }
}

#[test]
fn grants_open_a_file_whose_first_open_was_interrupted() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = DataLayout::new(tmp.path());
    create_private_dir(&layout.permissions_dir()).unwrap();
    create_private_file(&layout.permissions_db()).unwrap();
    // The schema was being written when the process died.
    let mut conn = Connection::open(layout.permissions_db()).unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute_batch(PERMISSIONS_SQL).unwrap();
    drop(tx);
    drop(conn);

    let store = open(tmp.path());
    assert_eq!(schema_objects(&store.lock()).unwrap(), packaged());
    store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
}

#[test]
fn grants_refuse_a_corrupt_store_without_resetting_it() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = DataLayout::new(tmp.path());
    create_private_dir(&layout.permissions_dir()).unwrap();
    std::fs::write(layout.permissions_db(), &FX.corrupt).unwrap();
    let err = PermissionStore::open(&layout, &settings()).unwrap_err();
    assert!(err.to_string().contains("unavailable"), "{err}");
    assert_eq!(
        std::fs::read_to_string(layout.permissions_db()).unwrap(),
        FX.corrupt
    );
}

#[test]
fn grants_unavailable_storage_is_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = DataLayout::new(tmp.path());
    // The store's directory cannot be created.
    std::fs::write(layout.permissions_dir(), &FX.corrupt).unwrap();
    assert!(PermissionStore::open(&layout, &settings()).is_err());
}

#[test]
fn grants_refuse_high_risk_and_malformed_grants() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let mut high = new_grant("email_access");
    high.risk = Risk::High;
    assert_eq!(refused(store.grant(&high, FX.now_ms)), Code::HighRisk);

    let mut unknown = new_grant("email_access");
    unknown.category = Category::unknown();
    assert_eq!(
        refused(store.grant(&unknown, FX.now_ms)),
        Code::InvalidGrant
    );

    let mut elsewhere = new_grant("documents_edit");
    elsewhere.selector = Some(Selector::Category(new_grant("email_access").category));
    assert_eq!(
        refused(store.grant(&elsewhere, FX.now_ms)),
        Code::InvalidGrant
    );
    assert!(
        store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn grants_save_list_and_deduplicate() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let first = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    let again = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    assert_eq!(first, again);
    let other = store
        .grant(&new_grant("documents_edit"), FX.now_ms)
        .unwrap();
    assert_ne!(first, other);
    let saved = store
        .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
        .unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved.iter().all(|g| !g.grant.revoked));
    assert!(
        store
            .list(&FX.turn.owner, "another-host", FX.now_ms)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list("another-owner", &FX.turn.host, FX.now_ms)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn grants_remember_a_batch_or_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let access = new_grant("email_access");
    let action = new_grant("email_action");
    let ids = store
        .remember(&[access.clone(), action, access], FX.now_ms)
        .unwrap();
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[0], ids[2]);
    assert_ne!(ids[0], ids[1]);
    assert_eq!(
        store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
            .len(),
        2
    );

    let mut high = new_grant("documents_edit");
    high.risk = Risk::High;
    assert_eq!(
        refused(store.remember(&[new_grant("documents_edit"), high], FX.now_ms)),
        Code::HighRisk
    );
    assert_eq!(
        store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
            .len(),
        2
    );
    assert!(store.remember(&[], FX.now_ms).unwrap().is_empty());
}

#[test]
fn grants_views_are_plain_words() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let mut ids = BTreeMap::new();
    for shown in &FX.views {
        let id = store.grant(&new_grant(&shown.grant), FX.now_ms).unwrap();
        ids.insert(id.as_str().to_owned(), shown);
    }
    let views = store
        .views(&FX.turn.owner, &FX.turn.host, FX.now_ms)
        .unwrap();
    assert_eq!(views.len(), FX.views.len());
    for view in views {
        let shown = ids[&view.id];
        let g = new_grant(&shown.grant);
        assert_eq!(view.kind, approval_kind(g.kind), "{}", shown.grant);
        assert_eq!(view.category, g.category.as_str(), "{}", shown.grant);
        assert_eq!(view.account, shown.account, "{}", shown.grant);
        assert_eq!(view.scope, shown.scope, "{}", shown.grant);
        assert_eq!(view.granted_at_ms, FX.now_ms);
    }
}

#[test]
fn grants_expire_after_their_configured_lifetime() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
    let first = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    let still = FX.now_ms + life - 1;
    assert_eq!(
        store.grant(&new_grant("email_access"), still).unwrap(),
        first
    );
    assert_eq!(
        store
            .list(&FX.turn.owner, &FX.turn.host, still)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .views(&FX.turn.owner, &FX.turn.host, still)
            .unwrap()
            .len(),
        1
    );

    let expired = FX.now_ms + life;
    drop(store);
    let mut longer = settings();
    longer.grant_lifetime *= 2;
    let store = PermissionStore::open(&DataLayout::new(tmp.path()), &longer).unwrap();
    assert!(
        store
            .list(&FX.turn.owner, &FX.turn.host, expired)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .views(&FX.turn.owner, &FX.turn.host, expired)
            .unwrap()
            .is_empty()
    );
    let renewed = store.grant(&new_grant("email_access"), expired).unwrap();
    assert_ne!(first, renewed);
    let saved = store.list(&FX.turn.owner, &FX.turn.host, expired).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, renewed);
    assert_eq!(saved[0].issued_at_ms, expired);
    // The clock was set back to before the permission was given.
    assert_eq!(
        grant_in(&store.lock(), renewed.as_str(), expired - 1).unwrap(),
        Err(Code::AuthorityExpired)
    );
    let views = store.views(&FX.turn.owner, &FX.turn.host, expired).unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].id.as_str(), renewed.as_str());
    assert_eq!(views[0].granted_at_ms, expired);
    assert_eq!(views[0].expires_at_ms, expired + 2 * life);
    assert!(store.revoke(&renewed, expired).unwrap());
    // A clock correction must not restore the superseded permission.
    assert!(
        store
            .list(&FX.turn.owner, &FX.turn.host, still)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn grants_restart_keeps_only_ongoing_grants() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let kept = store
        .grant(&new_grant("documents_edit"), FX.now_ms)
        .unwrap();
    let revoked = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
    let disconnected = new_grant("email_action");
    store.grant(&disconnected, FX.now_ms).unwrap();
    assert!(store.revoke(&revoked, FX.now_ms).unwrap());
    assert!(!store.revoke(&revoked, FX.now_ms).unwrap());
    let account = disconnected.account.as_deref().unwrap();
    assert_eq!(store.disconnect(account, FX.now_ms).unwrap(), 1);
    let list = |store: &PermissionStore| {
        store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
    };
    let before = list(&store);
    drop(store);

    let store = open(tmp.path());
    let saved = list(&store);
    assert_eq!(saved, before);
    assert_eq!(saved.iter().map(|g| &g.id).collect::<Vec<_>>(), [&kept]);
    assert_eq!(
        store
            .lookup(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn grants_a_saved_grant_evy_could_not_have_written_is_an_error() {
    let documents = r#"{"category":"documents"}"#;
    for (column, stored) in [
        ("owner", " "),
        ("host", ""),
        ("account", ""),
        ("kind", "borrowed"),
        ("category", "borrowed"),
        ("category", Category::unknown().as_str()),
        ("operation", "borrowed"),
        ("operation", &wire_name(&EffectKind::Unknown)),
        ("selector", "borrowed"),
        ("selector", r#"{"folder":" "}"#),
        ("selector", documents),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        store
            .grant(&new_grant("documents_edit"), FX.now_ms)
            .unwrap();
        let bad = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
        store
            .lock()
            .execute(
                &format!("UPDATE grants SET {column} = ?2 WHERE id = ?1"),
                params![bad.as_str(), stored],
            )
            .unwrap();

        let (mut owner, mut host) = (FX.turn.owner.as_str(), FX.turn.host.as_str());
        match column {
            "owner" => owner = stored,
            "host" => host = stored,
            _ => {}
        }
        let errors = [
            store.list(owner, host, FX.now_ms).unwrap_err().to_string(),
            store.views(owner, host, FX.now_ms).unwrap_err().to_string(),
            format!(
                "{:#}",
                grant_in(&store.lock(), bad.as_str(), FX.now_ms).unwrap_err()
            ),
        ];
        for error in errors {
            assert!(error.contains(column), "{column} {stored:?}: {error}");
            assert!(!error.contains("borrowed"), "{error}");
        }
        // A grant that no longer counts is refused for that, whatever it holds.
        let life = store.grant_lifetime_ms();
        assert_eq!(
            grant_in(&store.lock(), bad.as_str(), FX.now_ms + life).unwrap(),
            Err(Code::AuthorityExpired)
        );
    }
}

#[test]
fn grants_read_grant_never_authorizes_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(tmp.path());
    let read = store.grant(&new_grant("taxes_read"), FX.now_ms).unwrap();
    let edit = op("tax-edit", "tax_edit");
    let assessment = assess(&edit);
    let grants = store
        .lookup(&FX.turn.owner, &FX.turn.host, FX.now_ms)
        .unwrap();
    let Decision::Ask(checks) =
        decide(&edit, &assessment, &Coverage::none(&edit), &grants).decision
    else {
        panic!("an edit on a read grant must ask");
    };
    assert!(checks.iter().any(|c| c.kind == Kind::Action));
    assert!(checks.iter().all(|c| c.kind != Kind::Access));

    let as_action = [(Kind::Action, Authority::Grant(read))];
    let dispatched = store.dispatch(&edit, &assessment.category, &as_action, &[], FX.now_ms);
    assert_eq!(refused(dispatched), Code::GrantMismatch);
    assert_eq!(store.state(edit.id()).unwrap(), None);
}
