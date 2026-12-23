//! The permission store: the grants the owner asked EVY to remember, the operations EVY
//! dispatches on their authority (see [`super::operations`]) and the audit history of both.
//!
//! - **Separate and private.** One SQLite database at [`DataLayout::permissions_db`], apart
//!   from the chat store, sync, exports and every runtime mount. Its directory is owner-only and
//!   the database and SQLite's side files are tightened to owner-only on every open.
//! - **One schema.** `config/contracts/permissions.sql` is applied to an empty database in one
//!   transaction. A database that holds anything else than exactly that schema, or fails SQLite's
//!   integrity check, is refused and left exactly as it was: dispatch history is never silently
//!   reset.
//! - **Fail closed.** Every failure to read or commit is a [`StoreUnavailable`]: the caller
//!   pauses protected work and keeps ordinary tasks running. Nothing here is ever a reason to
//!   proceed.
//! - **Grants.** A grant is a category-level permission for one owner on one host, optionally
//!   narrowed to an account, a document, folder or site, and one effect. A high-risk approval is
//!   never stored as a grant. It counts for the configured lifetime from `issued_at_ms`; saving
//!   it again after that records a new grant and leaves the old id expired. Revoking a grant, or
//!   disconnecting its account, counts for every operation not yet dispatched: the dispatch
//!   checks each grant again in its own transaction.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use anyhow::{Context, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::operations::{self, AuditReason, Code, Refusal, Source};
use super::policy::{Category, Grant, Selector};
use crate::api::{ApprovalKind, AuditOutcome, GrantView};
use crate::config::{DataLayout, PermissionSettings, create_private_dir};
use crate::contracts::{FILES, fill, load, placeholders, wire_name};
use crate::engine::policy::table::{CheckSource, EffectKind, Kind, PERMISSIONS, Risk};
use crate::store::set_pragmas;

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
    pub(crate) fn open(
        layout: &DataLayout,
        settings: &PermissionSettings,
    ) -> Result<PermissionStore, StoreUnavailable> {
        PermissionStore::open_at(&layout.permissions_db(), settings)
    }

    /// Open, or create, the permission store at `path`. Its directory is made owner-only.
    pub(crate) fn open_at(
        path: &Path,
        settings: &PermissionSettings,
    ) -> Result<PermissionStore, StoreUnavailable> {
        let dir = (path.parent())
            .filter(|dir| !dir.as_os_str().is_empty())
            .ok_or_else(|| anyhow!("{} has no directory", path.display()))?;
        create_private_dir(dir)?;
        create_private_file(path)?;
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(settings.busy_timeout)?;
        let check: String = conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .with_context(|| format!("checking {}", path.display()))?;
        if check != PERMISSION_STORE.healthy {
            return Err(anyhow!("{} is damaged: {check}", path.display()).into());
        }
        // First, because setting the journal mode writes to the file.
        ensure_schema(&mut conn).with_context(|| format!("opening {}", path.display()))?;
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
        operations::append(
            tx,
            &operations::Row {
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
    let id = crate::record::new_id();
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

/// The stored word of a unit variant.
pub(super) fn word<T: Serialize>(value: &T) -> String {
    wire_name(value)
}

/// What the word stored in `column` names.
pub(super) fn from_word<T: DeserializeOwned>(column: &str, word: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(word.to_owned()))
        .map_err(|_error| unreadable(column))
}

/// The stored value itself is left out: it may be anything, and errors are logged.
pub(super) fn unreadable(column: &str) -> anyhow::Error {
    anyhow!("the permission store holds a {column} EVY does not write")
}

type SchemaObject = (String, String, Option<String>);

/// `(type, name, sql)` of everything the database holds.
fn schema_objects(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    conn.prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect()
}

/// Create the packaged schema in an empty database; refuse any other that does not hold exactly
/// that schema.
fn ensure_schema(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found = schema_objects(&tx)?;
    if found.is_empty() {
        tx.execute_batch(PERMISSIONS_SQL)
            .context("creating the permission schema")?;
        return tx.commit().context("committing the permission schema");
    }
    let packaged = Connection::open_in_memory()?;
    packaged.execute_batch(PERMISSIONS_SQL)?;
    ensure!(
        found == schema_objects(&packaged)?,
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

pub(crate) const PERMISSIONS_SQL: &str =
    include_str!("../../../../config/contracts/permissions.sql");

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

pub(crate) const AUDIT_OUTCOMES: [AuditOutcome; 8] = [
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
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::config::Settings;
    use crate::engine::operations::Authority;
    use crate::engine::policy::{
        Coverage, Decision, Facts, Operation, TurnContext, assess, decide,
    };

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
        pub verdict: operations::Verdict,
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
        serde_json::from_str(include_str!("../../../../config/fixtures/host/grants.json")).unwrap()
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
    fn grants_two_first_opens_at_once_create_one_schema() {
        for _ in 0..FX.race_rounds {
            let tmp = tempfile::tempdir().unwrap();
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let opens = [(); 2].map(|()| {
                    scope.spawn(|| {
                        start.wait();
                        PermissionStore::open(&DataLayout::new(tmp.path()), &settings())
                    })
                });
                for opened in opens {
                    let store = opened.join().unwrap().unwrap();
                    assert_eq!(schema_objects(&store.lock()).unwrap(), packaged());
                }
            });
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
}
