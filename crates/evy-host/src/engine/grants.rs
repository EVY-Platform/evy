//! The permission store: the grants the owner asked EVY to remember, the operations EVY dispatches
//! on their authority (see [`super::operations`]) and the audit history of both.
//!
//! It is one SQLite database at [`permissions_db`](crate::config::DataLayout::permissions_db), readable by the owner only and
//! apart from the chat store, sync, exports and every folder a runtime writes.
//!
//! Every failure to read or commit is a [`StoreUnavailable`]. Nothing here is ever a reason to
//! proceed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use anyhow::{Context, anyhow, ensure};
use evy_contracts::{FILES, fill, load, placeholders, wire_name};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use serde::Deserialize;

use super::audit::{self, AuditReason, Code, Source, from_word, unreadable, word};
use super::policy::{Category, Grant, Selector};
use crate::api::{ApprovalKind, AuditOutcome, GrantView};
use crate::config::PermissionSettings;
#[cfg(test)]
use crate::config::{DataLayout, create_private_dir};
use crate::engine::policy::table::{CheckSource, EffectKind, Kind, PERMISSIONS, Risk};
use crate::store::{connect_existing, set_pragmas};

/// The store could not read or commit what protected work depends on. Pause that work; keep
/// verifiably ordinary tasks available.
#[derive(Debug)]
pub(crate) struct StoreUnavailable(anyhow::Error);

impl std::fmt::Display for StoreUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the permission store is unavailable: {:#}", self.0)
    }
}

impl std::error::Error for StoreUnavailable {}

impl From<anyhow::Error> for StoreUnavailable {
    fn from(error: anyhow::Error) -> StoreUnavailable {
        StoreUnavailable(error)
    }
}

impl From<rusqlite::Error> for StoreUnavailable {
    fn from(error: rusqlite::Error) -> StoreUnavailable {
        StoreUnavailable(error.into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct GrantId(String);

impl GrantId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for GrantId {
    fn from(id: String) -> GrantId {
        GrantId(id)
    }
}

#[derive(Debug)]
pub(crate) enum Refusal {
    Refused(Code),
    /// Pause protected work.
    Unavailable(StoreUnavailable),
}

impl Refusal {
    #[cfg(test)]
    pub(crate) fn code(&self) -> Option<Code> {
        match self {
            Refusal::Refused(code) => Some(*code),
            Refusal::Unavailable(_) => None,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Refused(code) => write!(f, "refused: {}", word(code)),
            Refusal::Unavailable(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Refusal {}

impl From<StoreUnavailable> for Refusal {
    fn from(e: StoreUnavailable) -> Refusal {
        Refusal::Unavailable(e)
    }
}

/// A category-level permission for one owner on one host, optionally narrowed to an account, a
/// document, folder or site, and one effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewGrant {
    pub owner: String,
    pub host: String,
    /// The stable id of the account or connection; `None` for local work.
    pub account: Option<String>,
    pub account_label: Option<String>,
    pub category: Category,
    pub kind: Kind,
    pub selector: Option<Selector>,
    /// The only effect it permits; `None` for any effect of its kind.
    pub operation: Option<EffectKind>,
    /// The risk the question was asked at ([`super::policy::Check::risk`]). A high-risk
    /// approval is never remembered.
    pub risk: Risk,
}

impl NewGrant {
    fn grant(&self) -> Grant {
        Grant {
            owner: self.owner.clone(),
            host: self.host.clone(),
            account: self.account.clone(),
            category: self.category.clone(),
            kind: self.kind,
            selector: self.selector.clone(),
            operation: self.operation,
            revoked: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedGrant {
    pub id: GrantId,
    pub grant: Grant,
    pub account_label: Option<String>,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

pub(crate) struct PermissionStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    settings: PermissionSettings,
}

impl std::fmt::Debug for PermissionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl PermissionStore {
    /// Creates the permission store at `path`, where [`holds_tables`](crate::store::holds_tables)
    /// finds none.
    pub(crate) fn create_at(
        path: &Path,
        settings: &PermissionSettings,
    ) -> Result<PermissionStore, StoreUnavailable> {
        create_private_file(path)?;
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        PermissionStore::ready(conn, path, settings, create_schema)
    }

    /// Opens the permission store that is at `path`. A file that is not there, holds nothing, fails
    /// SQLite's integrity check or has another schema is refused, and left as it is.
    pub(crate) fn open_existing_at(
        path: &Path,
        settings: &PermissionSettings,
    ) -> Result<PermissionStore, StoreUnavailable> {
        PermissionStore::ready(connect_existing(path)?, path, settings, check_schema)
    }

    #[cfg(test)]
    pub(crate) fn open(
        layout: &DataLayout,
        settings: &PermissionSettings,
    ) -> Result<PermissionStore, StoreUnavailable> {
        let path = layout.permissions_db();
        create_private_dir(&layout.permissions_dir())?;
        if crate::store::holds_tables(&path)? {
            PermissionStore::open_existing_at(&path, settings)
        } else {
            PermissionStore::create_at(&path, settings)
        }
    }

    /// The database and SQLite's side files are made owner-only each time; the layout does the same
    /// to their folder.
    fn ready(
        mut conn: Connection,
        path: &Path,
        settings: &PermissionSettings,
        schema: impl FnOnce(&mut Connection) -> anyhow::Result<()>,
    ) -> Result<PermissionStore, StoreUnavailable> {
        conn.busy_timeout(settings.busy_timeout)?;
        let check: String = conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .with_context(|| format!("checking {}", path.display()))?;
        if check != PERMISSION_STORE.healthy {
            return Err(anyhow!("{} is damaged: {check}", path.display()).into());
        }
        // First, because setting the journal mode writes to the file.
        schema(&mut conn).with_context(|| format!("opening {}", path.display()))?;
        set_pragmas(
            &mut conn,
            &PERMISSION_STORE.pragmas,
            path,
            settings.busy_timeout,
        )?;
        tighten(path)?;
        Ok(PermissionStore {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            settings: settings.clone(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn settings(&self) -> &PermissionSettings {
        &self.settings
    }

    pub(super) fn grant_lifetime_ms(&self) -> i64 {
        i64::try_from(self.settings.grant_lifetime.as_millis()).unwrap_or(i64::MAX)
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave a half-applied transaction (it rolls back
        // on drop), so a poisoned lock is still safe to use.
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn transact<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> anyhow::Result<T>,
    ) -> Result<T, StoreUnavailable> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit().context("committing")?;
        Ok(value)
    }

    /// [`PermissionStore::transact`] for work that appends audit events: the oldest beyond the
    /// newest `audit_rows` are dropped once, just before the commit.
    pub(super) fn audited<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> anyhow::Result<T>,
    ) -> Result<T, StoreUnavailable> {
        let keep = i64::try_from(self.settings.limits.audit_rows).unwrap_or(i64::MAX);
        self.transact(|tx| {
            let value = f(tx)?;
            tx.execute(
                "DELETE FROM audit WHERE id <= (SELECT MAX(id) FROM audit) - ?1",
                [keep],
            )?;
            Ok(value)
        })
    }

    /// [`Self::remember`] for one grant.
    #[cfg(test)]
    pub(crate) fn grant(&self, new: &NewGrant, now_ms: i64) -> Result<GrantId, Refusal> {
        let mut ids = self.remember(std::slice::from_ref(new), now_ms)?;
        Ok(ids.swap_remove(0))
    }

    /// Remember every grant in one transaction, or none of them. An empty batch writes nothing.
    /// One high-risk or malformed grant refuses the batch. A grant already in force keeps its id.
    pub(crate) fn remember(&self, new: &[NewGrant], now_ms: i64) -> Result<Vec<GrantId>, Refusal> {
        for grant in new {
            if grant.risk >= Risk::High {
                return Err(Refusal::Refused(Code::HighRisk));
            }
            if malformed(&grant.grant()).is_some() {
                return Err(Refusal::Refused(Code::InvalidGrant));
            }
        }
        if new.is_empty() {
            return Ok(Vec::new());
        }
        let ids = self.transact(|tx| {
            let mut ids = Vec::with_capacity(new.len());
            for grant in new {
                ids.push(insert_grant(tx, grant, now_ms, self.grant_lifetime_ms())?);
            }
            Ok(ids)
        })?;
        Ok(ids.into_iter().map(GrantId).collect())
    }

    pub(crate) fn list(
        &self,
        owner: &str,
        host: &str,
        now_ms: i64,
    ) -> Result<Vec<SavedGrant>, StoreUnavailable> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT id, owner, host, account, account_label, category, kind, selector, operation,
                    issued_at_ms, expires_at_ms
             FROM grants
             WHERE owner = ?1 AND host = ?2
               AND revoked_at_ms IS NULL AND disconnected_at_ms IS NULL
             ORDER BY issued_at_ms, id",
        )?;
        let rows = stmt.query_map(params![owner, host], StoredGrant::read)?;
        let mut out = Vec::new();
        for row in rows {
            let stored = row?;
            if stored.issued_at_ms <= now_ms && now_ms < stored.expires_at_ms {
                out.push(stored.decode()?);
            }
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn lookup(
        &self,
        owner: &str,
        host: &str,
        now_ms: i64,
    ) -> Result<Vec<Grant>, StoreUnavailable> {
        Ok((self.list(owner, host, now_ms)?.into_iter())
            .map(|saved| saved.grant)
            .collect())
    }

    pub(crate) fn views(
        &self,
        owner: &str,
        host: &str,
        now_ms: i64,
    ) -> Result<Vec<GrantView>, StoreUnavailable> {
        Ok((self.list(owner, host, now_ms)?.iter()).map(view).collect())
    }

    /// Withdraw a grant: no later dispatch can rely on it. Returns whether it was in force.
    pub(crate) fn revoke(&self, id: &GrantId, now_ms: i64) -> Result<bool, StoreUnavailable> {
        self.audited(|tx| {
            let Some((kind, category)) = tx
                .query_row(
                    "SELECT kind, category FROM grants
                     WHERE id = ?1 AND revoked_at_ms IS NULL AND disconnected_at_ms IS NULL",
                    [id.as_str()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
            else {
                return Ok(false);
            };
            tx.execute(
                "UPDATE grants SET revoked_at_ms = ?2 WHERE id = ?1",
                params![id.as_str(), now_ms],
            )?;
            let ended = Ended {
                id: id.as_str(),
                kind: from_word("kind", &kind)?,
                category: &category,
                code: Code::GrantRevoked,
            };
            ended.record(tx, now_ms)?;
            Ok(true)
        })
    }

    /// The owner disconnected `account`: every grant for it stops counting. Returns
    /// how many were in force.
    #[cfg(test)]
    pub(crate) fn disconnect(&self, account: &str, now_ms: i64) -> Result<usize, StoreUnavailable> {
        self.audited(|tx| {
            let grants: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT id, kind, category FROM grants
                     WHERE account = ?1 AND revoked_at_ms IS NULL AND disconnected_at_ms IS NULL",
                )?;
                let rows =
                    stmt.query_map([account], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            tx.execute(
                "UPDATE grants SET disconnected_at_ms = ?2
                 WHERE account = ?1 AND disconnected_at_ms IS NULL",
                params![account, now_ms],
            )?;
            for (id, kind, category) in &grants {
                let ended = Ended {
                    id,
                    kind: from_word("kind", kind)?,
                    category,
                    code: Code::AccountDisconnected,
                };
                ended.record(tx, now_ms)?;
            }
            Ok(grants.len())
        })
    }
}

pub(super) fn grant_in(
    conn: &Connection,
    id: &str,
    now_ms: i64,
) -> anyhow::Result<Result<Grant, Code>> {
    let row = conn
        .query_row(
            "SELECT id, owner, host, account, account_label, category, kind, selector, operation,
                    issued_at_ms, expires_at_ms, revoked_at_ms IS NOT NULL, disconnected_at_ms IS NOT NULL
             FROM grants WHERE id = ?1",
            [id],
            |row| Ok((StoredGrant::read(row)?, row.get(11)?, row.get(12)?)),
        )
        .optional()?;
    Ok(match row {
        None => Err(Code::UnknownGrant),
        Some((_, _, true)) => Err(Code::AccountDisconnected),
        Some((stored, ..)) if now_ms >= stored.expires_at_ms => Err(Code::AuthorityExpired),
        Some((_, true, _)) => Err(Code::GrantRevoked),
        Some((stored, ..)) if now_ms < stored.issued_at_ms => Err(Code::AuthorityExpired),
        Some((stored, ..)) => Ok(stored.decode()?.grant),
    })
}

struct Ended<'a> {
    id: &'a str,
    kind: Kind,
    category: &'a str,
    code: Code,
}

impl Ended<'_> {
    fn record(&self, tx: &Transaction<'_>, now_ms: i64) -> anyhow::Result<()> {
        audit::append(
            tx,
            &audit::Row {
                ts_ms: now_ms,
                operation: None,
                grant: Some(self.id),
                generation: None,
                kind: Some(self.kind),
                category: self.category,
                source: Source::OwnerRequest,
                reason: Some(AuditReason::Store(self.code)),
                outcome: AuditOutcome::Revoked,
                check: None,
                outside: false,
            },
        )
    }
}

/// Insert `new`, or return the id of the same grant already in force. `new` is valid.
/// A grant counts for `lifetime_ms` from `now_ms`; saving it again after that records a new one and
/// leaves the old id expired.
fn insert_grant(
    tx: &Transaction<'_>,
    new: &NewGrant,
    now_ms: i64,
    lifetime_ms: i64,
) -> anyhow::Result<String> {
    let selector = new
        .selector
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let operation = new.operation.as_ref().map(wire_name);
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM grants WHERE owner = ?1 AND host = ?2 AND account IS ?3
                AND category = ?4 AND kind = ?5 AND selector IS ?6 AND operation IS ?7
                AND revoked_at_ms IS NULL AND disconnected_at_ms IS NULL
                AND issued_at_ms <= ?8 AND expires_at_ms > ?8",
            params![
                new.owner,
                new.host,
                new.account,
                new.category.as_str(),
                new.kind.as_str(),
                selector,
                operation,
                now_ms
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    // A later clock correction cannot make a superseded grant valid again.
    tx.execute(
        "UPDATE grants SET revoked_at_ms = ?1 WHERE owner = ?2 AND host = ?3
                AND expires_at_ms <= ?1 AND revoked_at_ms IS NULL AND disconnected_at_ms IS NULL",
        params![now_ms, new.owner, new.host],
    )?;
    let id = crate::fresh::new_id();
    tx.execute(
        "INSERT INTO grants(id, owner, host, account, account_label, category, kind,
                            selector, operation, issued_at_ms, expires_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            new.owner,
            new.host,
            new.account,
            new.account_label,
            new.category.as_str(),
            new.kind.as_str(),
            selector,
            operation,
            now_ms,
            now_ms.saturating_add(lifetime_ms)
        ],
    )?;
    Ok(id)
}

/// The column of the first value no grant may hold.
fn malformed(grant: &Grant) -> Option<&'static str> {
    let named = |text: &str| !text.trim().is_empty();
    let selector_fits = |selector: &Selector| match selector {
        Selector::Document(target) | Selector::Folder(target) | Selector::Domain(target) => {
            named(target)
        }
        Selector::Category(category) => *category == grant.category,
    };
    [
        ("owner", named(&grant.owner)),
        ("host", named(&grant.host)),
        ("account", grant.account.as_deref().is_none_or(named)),
        ("category", grant.category.is_known()),
        ("operation", grant.operation != Some(EffectKind::Unknown)),
        (
            "selector",
            grant.selector.as_ref().is_none_or(selector_fits),
        ),
    ]
    .into_iter()
    .find_map(|(column, fits)| (!fits).then_some(column))
}

struct StoredGrant {
    id: String,
    owner: String,
    host: String,
    account: Option<String>,
    account_label: Option<String>,
    category: String,
    kind: String,
    selector: Option<String>,
    operation: Option<String>,
    issued_at_ms: i64,
    expires_at_ms: i64,
}

impl StoredGrant {
    /// The row's first eleven columns: id, owner, host, account, `account_label`, category, kind,
    /// selector, operation, `issued_at_ms` and `expires_at_ms`, in that order.
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredGrant> {
        Ok(StoredGrant {
            id: row.get(0)?,
            owner: row.get(1)?,
            host: row.get(2)?,
            account: row.get(3)?,
            account_label: row.get(4)?,
            category: row.get(5)?,
            kind: row.get(6)?,
            selector: row.get(7)?,
            operation: row.get(8)?,
            issued_at_ms: row.get(9)?,
            expires_at_ms: row.get(10)?,
        })
    }

    fn decode(self) -> anyhow::Result<SavedGrant> {
        let selector = (self.selector.as_deref())
            .map(|json| serde_json::from_str(json).map_err(|_error| unreadable("selector")))
            .transpose()?;
        let operation = (self.operation.as_deref())
            .map(|stored| from_word("operation", stored))
            .transpose()?;
        let grant = Grant {
            owner: self.owner,
            host: self.host,
            account: self.account,
            category: from_word("category", &self.category)?,
            kind: from_word("kind", &self.kind)?,
            selector,
            operation,
            revoked: false,
        };
        if let Some(column) = malformed(&grant) {
            return Err(unreadable(column));
        }
        Ok(SavedGrant {
            id: GrantId(self.id),
            grant,
            account_label: self.account_label,
            issued_at_ms: self.issued_at_ms,
            expires_at_ms: self.expires_at_ms,
        })
    }
}

fn view(saved: &SavedGrant) -> GrantView {
    let text = &PERMISSION_STORE.grants;
    let grant = &saved.grant;
    let account = grant
        .account
        .as_ref()
        .map(|_| (saved.account_label.clone()).unwrap_or_else(|| text.unnamed_account.clone()));
    let scope = grant.selector.as_ref().and_then(|selector| {
        let (template, target) = match selector {
            Selector::Document(target) => (&text.scopes.document, target),
            Selector::Folder(target) => (&text.scopes.folder, target),
            Selector::Domain(target) => (&text.scopes.domain, target),
            Selector::Category(_) => return None,
        };
        Some(fill(template, &[("target", target)]))
    });
    let effect = (grant.operation)
        .and_then(|effect| text.effects.get(&effect))
        .map(|effect| match &scope {
            Some(scope) => fill(
                &text.scope_and_effect,
                &[("scope", scope), ("effect", effect)],
            ),
            None => fill(&text.effect_only, &[("effect", effect)]),
        });
    GrantView {
        id: saved.id.0.clone(),
        kind: approval_kind(grant.kind),
        category: grant.category.as_str().to_owned(),
        account,
        scope: effect.or(scope),
        granted_at_ms: saved.issued_at_ms,
        expires_at_ms: saved.expires_at_ms,
    }
}

pub(super) fn approval_kind(kind: Kind) -> ApprovalKind {
    match kind {
        Kind::Access => ApprovalKind::Access,
        Kind::Action => ApprovalKind::Action,
    }
}

type SchemaObject = (String, String, Option<String>);

/// `(type, name, sql)` of everything the database holds.
fn schema_objects(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    conn.prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect()
}

/// Creates the packaged schema (`config/contracts/permissions.sql`) in one transaction. Dispatch
/// history is never silently reset, so a database that holds anything is refused.
fn create_schema(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(
        schema_objects(&tx)?.is_empty(),
        "it already holds a store; it is left as it is"
    );
    tx.execute_batch(PERMISSIONS_SQL)
        .context("creating the permission schema")?;
    tx.commit().context("committing the permission schema")
}

/// Refuses a database that holds anything else than exactly the packaged schema.
fn check_schema(conn: &mut Connection) -> anyhow::Result<()> {
    let packaged = Connection::open_in_memory()?;
    packaged.execute_batch(PERMISSIONS_SQL)?;
    ensure!(
        schema_objects(conn)? == schema_objects(&packaged)?,
        "its schema is not the one EVY creates; it is left as it is"
    );
    Ok(())
}

/// Create the database file owner-only before SQLite opens it, so it never exists with looser
/// bits. SQLite gives its journal and WAL files the database's mode.
fn create_private_file(path: &Path) -> anyhow::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, FILES.private_mode);
    options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    tighten(path)
}

pub(super) fn store_files(path: &Path) -> Vec<PathBuf> {
    let mut files = vec![path.to_path_buf()];
    for suffix in &PERMISSION_STORE.side_files {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        files.push(PathBuf::from(name));
    }
    files
}

fn tighten(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    for file in store_files(path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(FILES.private_mode);
        match std::fs::set_permissions(&file, mode) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("restricting {}", file.display()));
            }
            _ => {}
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

const PERMISSION_STORE_JSON: &str =
    include_str!("../../../../config/contracts/permission-store.json");
pub(crate) static PERMISSION_STORE: LazyLock<PermissionStoreContract> = LazyLock::new(|| {
    load(
        (
            "config/contracts/permission-store.json",
            PERMISSION_STORE_JSON,
        ),
        PermissionStoreContract::validate,
    )
});

const PERMISSIONS_SQL: &str = include_str!("../../../../config/contracts/permissions.sql");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionStoreContract {
    pub pragmas: Vec<(String, String)>,
    /// What `PRAGMA quick_check` answers for an intact database.
    pub healthy: String,
    /// Suffixes of the files SQLite keeps beside the database. Each is owner-only.
    pub side_files: Vec<String>,
    pub history: HistoryText,
    pub grants: GrantText,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryText {
    /// Each category, and the unknown one, as the owner would name it.
    pub subjects: BTreeMap<String, String>,
    /// The first sentence whose outcome matches, and whose source and kind match or are `null`,
    /// describes an event.
    pub sentences: Vec<HistorySentence>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistorySentence {
    pub outcome: AuditOutcome,
    pub source: Option<Source>,
    pub kind: Option<Kind>,
    /// Which answer required the check; absent matches any.
    #[serde(default)]
    pub check: Option<CheckSource>,
    /// Mentions `{subject}`.
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantText {
    pub unnamed_account: String,
    pub scopes: ScopeText,
    /// Each effect a grant can be limited to, as a gerund.
    pub effects: BTreeMap<EffectKind, String>,
    /// Mentions `{effect}`.
    pub effect_only: String,
    /// Mentions `{scope}` and `{effect}`.
    pub scope_and_effect: String,
}

/// Each mentions `{target}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeText {
    pub document: String,
    pub folder: String,
    pub domain: String,
}

impl PermissionStoreContract {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.pragmas.is_empty() && !self.healthy.is_empty() && !self.side_files.is_empty(),
            "pragmas, the health answer and side files are required"
        );
        ensure!(
            (self.history.subjects.keys()).eq(&PERMISSIONS.vocabulary.subjects()),
            "history must name every category and the unknown one"
        );
        for sentence in &self.history.sentences {
            placeholders(&sentence.text, &["subject"])?;
        }
        for outcome in AUDIT_OUTCOMES {
            ensure!(
                self.history.sentences.iter().any(|s| s.outcome == outcome
                    && s.source.is_none()
                    && s.kind.is_none()
                    && s.check.is_none()),
                "the {} outcome needs a sentence for any source and kind",
                wire_name(&outcome)
            );
        }
        let text = &self.grants;
        for scope in [
            &text.scopes.document,
            &text.scopes.folder,
            &text.scopes.domain,
        ] {
            placeholders(scope, &["target"])?;
        }
        placeholders(&text.effect_only, &["effect"])?;
        placeholders(&text.scope_and_effect, &["scope", "effect"])?;
        for effect in EffectKind::ALL {
            ensure!(
                text.effects.contains_key(&effect) == (effect != EffectKind::Unknown),
                "grant text must name every known effect"
            );
        }
        Ok(())
    }
}

const AUDIT_OUTCOMES: [AuditOutcome; 8] = [
    AuditOutcome::Requested,
    AuditOutcome::Allowed,
    AuditOutcome::Denied,
    AuditOutcome::Revoked,
    AuditOutcome::Dispatched,
    AuditOutcome::Completed,
    AuditOutcome::Failed,
    AuditOutcome::Unknown,
];

#[cfg(test)]
pub(super) mod tests;
