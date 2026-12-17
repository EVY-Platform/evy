//! The permission store: the grants the owner asked EVY to remember, the operations EVY
//! dispatches on their authority (see [`super::operations`]) and the audit history of both.
//!
//! - **Separate and private.** One SQLite database at [`DataLayout::permissions_db`], apart
//!   from the chat store, sync, exports and every runtime mount. Its directory is owner-only and
//!   the database and SQLite's side files are tightened to owner-only on every open.
//! - **Versioned.** `config/contracts/permissions.sql` holds numbered migrations; each runs in
//!   its own transaction and records its number in `user_version`. A database written by a newer
//!   build, or one that fails SQLite's integrity check, is refused and left exactly as it was:
//!   dispatch history is never silently reset.
//! - **Fail closed.** Every failure to read or commit is a [`StoreUnavailable`]: the caller
//!   pauses protected work and keeps ordinary tasks running. Nothing here is ever a reason to
//!   proceed.
//! - **Grants.** A grant is a category-level permission for one owner on one host, optionally
//!   narrowed to an account, a document, folder or site, and one effect. A high-risk approval is
//!   never stored as a grant. It counts for the configured lifetime from `issued_at_ms`; saving
//!   it again after that records a new grant and leaves the old id expired. Revoking a grant, or
//!   disconnecting its account, takes effect in the same transaction for every operation still
//!   waiting on it.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, anyhow, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::operations::{self, AuditReason, Code, Refusal, Source};
use super::policy::{Category, EffectKind, Grant, Kind, Risk, Selector};
use crate::api::{ApprovalKind, AuditOutcome, GrantView};
use crate::config::{DataLayout, PermissionSettings, create_private_dir};
use crate::contracts::{FILES, PERMISSION_STORE, PERMISSIONS, PERMISSIONS_SQL, fill, wire_name};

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

/// The host-issued id of a saved grant.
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

/// A permission the owner asked EVY to remember after answering a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewGrant {
    pub owner: String,
    pub host: String,
    /// The stable id of the account or connection; `None` for local work.
    pub account: Option<String>,
    /// How the integration names that account, shown in the owner's list.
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

/// A grant in force, as the owner's list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedGrant {
    pub id: GrantId,
    pub grant: Grant,
    pub account_label: Option<String>,
    /// When it was saved. It stops counting once the configured lifetime has passed.
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

pub(crate) struct PermissionStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    settings: PermissionSettings,
    /// The decision table version operations must still be decided under at dispatch.
    policy_version: u32,
}

impl std::fmt::Debug for PermissionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl PermissionStore {
    /// Open, or create, the host's permission store.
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
        PermissionStore::open_with(path, settings, PERMISSIONS_SQL)
    }

    fn open_with(
        path: &Path,
        settings: &PermissionSettings,
        migrations: &str,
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
        for (pragma, value) in &PERMISSION_STORE.pragmas {
            conn.pragma_update(None, pragma, value)?;
        }
        migrate(&mut conn, migrations)?;
        // Freeze each legacy grant's expiry on upgrade. Future changes to the default
        // only affect new grants, even if a previously expired permission was reissued.
        let lifetime = i64::try_from(settings.grant_lifetime.as_millis()).unwrap_or(i64::MAX);
        conn.execute(
            "UPDATE grants SET expires_at_ms = CAST(issued_at_ms + ?1 AS INTEGER)
                     WHERE expires_at_ms IS NULL",
            [lifetime],
        )?;
        tighten(path)?;
        Ok(PermissionStore {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            settings: settings.clone(),
            policy_version: PERMISSIONS.policy_version,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The decision table version a dispatch must still be decided under.
    pub(crate) fn policy_version(&self) -> u32 {
        self.policy_version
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

    /// Run `f` in one immediate transaction and commit what it wrote, whatever it returns.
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

    /// Remember a grant. A high-risk approval, an unknown subject or a selector that names
    /// another category is refused. Saving one that is already in force returns its id. One
    /// that has expired is saved again under a new id; the expired id stays expired.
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
            if !valid(grant) {
                return Err(Refusal::Refused(Code::InvalidGrant));
            }
        }
        if new.is_empty() {
            return Ok(Vec::new());
        }
        let policy_version = self.policy_version;
        let ids = self.transact(|tx| {
            let mut ids = Vec::with_capacity(new.len());
            for grant in new {
                ids.push(insert_grant(
                    tx,
                    grant,
                    policy_version,
                    now_ms,
                    self.grant_lifetime_ms(),
                )?);
            }
            Ok(ids)
        })?;
        Ok(ids.into_iter().map(GrantId).collect())
    }

    /// The grants in force for `owner` on `host` at `now_ms`, oldest first.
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
            // A grant whose words the current vocabulary no longer has covers nothing.
            if stored.issued_at_ms <= now_ms
                && now_ms < stored.expires_at_ms
                && let Some(saved) = stored.decode()
            {
                out.push(saved);
            }
        }
        Ok(out)
    }

    /// The grants in force for `owner` on `host` at `now_ms`, as [`super::policy::decide`] takes
    /// them.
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

    /// The owner's list of grants in force at `now_ms`, in plain words.
    pub(crate) fn views(
        &self,
        owner: &str,
        host: &str,
        now_ms: i64,
    ) -> Result<Vec<GrantView>, StoreUnavailable> {
        Ok((self.list(owner, host, now_ms)?.iter()).map(view).collect())
    }

    /// Withdraw a grant. Every operation still waiting on it is invalidated in the same
    /// transaction. Returns whether the grant was in force.
    pub(crate) fn revoke(&self, id: &GrantId, now_ms: i64) -> Result<bool, StoreUnavailable> {
        let policy_version = self.policy_version;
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
                kind: from_word(&kind)?,
                category: &category,
                code: Code::GrantRevoked,
            };
            ended.record(tx, now_ms, policy_version)?;
            Ok(true)
        })
    }

    /// The owner disconnected `account`: every grant for it stops counting, and every
    /// operation waiting on one is invalidated. Returns how many grants were in force.
    #[cfg(test)]
    pub(crate) fn disconnect(&self, account: &str, now_ms: i64) -> Result<usize, StoreUnavailable> {
        let policy_version = self.policy_version;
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
                    kind: from_word(kind)?,
                    category,
                    code: Code::AccountDisconnected,
                };
                ended.record(tx, now_ms, policy_version)?;
            }
            Ok(grants.len())
        })
    }

    #[cfg(test)]
    pub(super) fn set_policy_version(&mut self, version: u32) {
        self.policy_version = version;
    }
}

/// The grant `id` as [`super::policy::decide`] would see it at `now_ms`, or why it no longer
/// counts.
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
        Some((stored, ..)) => {
            if now_ms < stored.issued_at_ms {
                Err(Code::AuthorityExpired)
            } else {
                stored
                    .decode()
                    .map(|saved| saved.grant)
                    .ok_or(Code::GrantMismatch)
            }
        }
    })
}

/// A grant that just stopped counting.
struct Ended<'a> {
    id: &'a str,
    kind: Kind,
    category: &'a str,
    code: Code,
}

impl Ended<'_> {
    fn record(&self, tx: &Transaction<'_>, now_ms: i64, policy_version: u32) -> anyhow::Result<()> {
        operations::append(
            tx,
            &operations::Row {
                ts_ms: now_ms,
                operation: None,
                grant: Some(self.id),
                generation: None,
                kind: Some(self.kind),
                category: self.category,
                policy_version,
                source: Source::OwnerRequest,
                reason: Some(AuditReason::Store(self.code)),
                outcome: AuditOutcome::Revoked,
                check: None,
            },
        )?;
        operations::invalidate_by_grant(tx, self.id, self.code, now_ms)
    }
}

/// Insert `new`, or return the id of the same grant already in force. `new` is valid.
fn insert_grant(
    tx: &Transaction<'_>,
    new: &NewGrant,
    policy_version: u32,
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
                            selector, operation, policy_version, issued_at_ms, expires_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
            policy_version,
            now_ms,
            now_ms.saturating_add(lifetime_ms)
        ],
    )?;
    Ok(id)
}

/// Every constraint of a new grant names something real.
fn valid(new: &NewGrant) -> bool {
    let named = |text: &str| !text.trim().is_empty();
    named(&new.owner)
        && named(&new.host)
        && new.account.as_deref().is_none_or(named)
        && new.category.is_known()
        && new.operation != Some(EffectKind::Unknown)
        && new.selector.as_ref().is_none_or(|selector| match selector {
            Selector::Document(target) | Selector::Folder(target) | Selector::Domain(target) => {
                named(target)
            }
            Selector::Category(category) => *category == new.category,
        })
}

/// A `grants` row as stored.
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
    /// The row's first ten columns: id, owner, host, account, `account_label`, category, kind,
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

    fn decode(self) -> Option<SavedGrant> {
        let selector = match &self.selector {
            Some(json) => Some(serde_json::from_str(json).ok()?),
            None => None,
        };
        let operation = match &self.operation {
            Some(word) => Some(from_word(word).ok()?),
            None => None,
        };
        Some(SavedGrant {
            id: GrantId(self.id),
            grant: Grant {
                owner: self.owner,
                host: self.host,
                account: self.account,
                category: Category::try_from(self.category).ok()?,
                kind: from_word(&self.kind).ok()?,
                selector,
                operation,
                revoked: false,
            },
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

/// The unit variant a stored word names.
pub(super) fn from_word<T: DeserializeOwned>(word: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(word.to_owned()))
        .with_context(|| format!("{word:?} is not a stored permission word"))
}

/// The numbered sections of a migration script, in order, starting at 1 with no gaps.
fn migrations(script: &str) -> anyhow::Result<Vec<(u32, String)>> {
    let marker = &PERMISSION_STORE.migration_marker;
    let mut sections: Vec<(u32, String)> = Vec::new();
    for line in script.lines() {
        if let Some(number) = line.strip_prefix(marker.as_str()) {
            let version: u32 = number.trim().parse().context("migration version")?;
            let expected = sections.last().map_or(1, |(last, _)| last + 1);
            ensure!(
                version == expected,
                "migration {version} follows {}",
                expected - 1
            );
            sections.push((version, String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    ensure!(
        !sections.is_empty(),
        "the permission schema has no migrations"
    );
    Ok(sections)
}

fn schema_version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// Bring the schema up to the last migration, each in its own transaction. A newer schema is
/// refused and left alone.
fn migrate(conn: &mut Connection, script: &str) -> anyhow::Result<()> {
    let sections = migrations(script)?;
    let latest = sections.last().map_or(0, |(version, _)| *version);
    let current = schema_version(conn)?;
    ensure!(
        current <= latest,
        "the permission store has schema {current}, newer than this build's {latest}; \
         it is left as it is"
    );
    for (version, body) in sections {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another process may have migrated since the version was read.
        if schema_version(&tx)? >= version {
            continue;
        }
        tx.execute_batch(&body)
            .with_context(|| format!("applying permission schema {version}"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version}"))?;
        tx.commit()
            .with_context(|| format!("committing permission schema {version}"))?;
    }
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

/// The database and SQLite's side files beside it.
pub(super) fn store_files(path: &Path) -> Vec<PathBuf> {
    let mut files = vec![path.to_path_buf()];
    for suffix in &PERMISSION_STORE.side_files {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        files.push(PathBuf::from(name));
    }
    files
}

/// Make the database and every side file that exists owner-only.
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

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;
    use crate::config::Settings;
    use crate::engine::operations::{Authority, Outcome};
    use crate::engine::policy::{
        Coverage, Decision, Facts, Operation, TurnContext, assess, decide,
    };

    /// `config/fixtures/host/grants.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Fixture {
        pub turn: TurnContext,
        /// Operations, by name.
        pub operations: BTreeMap<String, Example>,
        /// Grants, by name, as the owner would save them.
        pub grants: BTreeMap<String, FixtureGrant>,
        /// The clock every test starts at.
        pub now_ms: i64,
        /// How long an answered question stays usable.
        pub answer_ms: i64,
        /// Prefixes each unique fake secret.
        pub secret_marker: String,
        /// The fewest audit events a pruning test keeps.
        pub audit_rows: usize,
        /// How often a revocation races a claim.
        pub race_rounds: usize,
        pub migration: Migration,
        /// Bytes that are not a SQLite database.
        pub corrupt: String,
        /// Sentences the owner's history must show.
        pub history: Vec<Said>,
        /// How grants read in the owner's list.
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
    pub(crate) struct Migration {
        /// A later section, appended to the packaged script.
        pub next: String,
        /// The table the later section adds.
        pub next_table: String,
        /// A later section whose second statement fails.
        pub broken: String,
        /// The table the broken section's first statement would add.
        pub broken_table: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Said {
        pub operation: String,
        pub kind: Option<Kind>,
        pub source: Source,
        pub verdict: operations::Verdict,
        pub text: String,
        /// Which answer required the check.
        #[serde(default)]
        pub check: Option<crate::engine::policy::CheckSource>,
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

    #[test]
    fn grants_first_use_creates_a_private_store() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(tmp.path());
        assert!(!layout.permissions_dir().exists());
        let store = open(tmp.path());
        assert_eq!(store.path(), layout.permissions_db());
        assert!(
            store
                .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
                .unwrap()
                .is_empty()
        );
        let conn = store.lock();
        assert_eq!(
            schema_version(&conn).unwrap(),
            migrations(PERMISSIONS_SQL).unwrap().last().unwrap().0
        );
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

    #[test]
    fn grants_upgrade_freezes_expiry_from_the_original_issue_time() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("legacy.db");
        let mut db = Connection::open(&path).unwrap();
        let (old, _) = PERMISSIONS_SQL.split_once("-- version: 2").unwrap();
        migrate(&mut db, old).unwrap();
        db.execute(
            "INSERT INTO grants(id, owner, host, category, kind, policy_version, issued_at_ms)
             VALUES ('legacy', ?1, ?2, 'email', 'access', 1, ?3)",
            params![FX.turn.owner, FX.turn.host, FX.now_ms],
        )
        .unwrap();
        drop(db);
        let store = PermissionStore::open_at(&path, &settings()).unwrap();
        let expiry: i64 = store
            .lock()
            .query_row(
                "SELECT expires_at_ms FROM grants WHERE id = 'legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(expiry, FX.now_ms + store.grant_lifetime_ms());
    }

    #[test]
    fn grants_migrate_from_an_older_schema_keeping_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let path = DataLayout::new(tmp.path()).permissions_db();
        let store = open(tmp.path());
        let id = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
        let latest = migrations(PERMISSIONS_SQL).unwrap().last().unwrap().0;
        drop(store);

        // A failing migration leaves the schema and the rows as they were.
        let broken = format!("{PERMISSIONS_SQL}\n{}", FX.migration.broken);
        let err = PermissionStore::open_with(&path, &settings(), &broken).unwrap_err();
        assert!(err.to_string().contains("unavailable"), "{err}");
        let conn = Connection::open(&path).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), latest);
        let table: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE name = ?1",
                [&FX.migration.broken_table],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(table, None);
        drop(conn);

        let next = format!("{PERMISSIONS_SQL}\n{}", FX.migration.next);
        let store = PermissionStore::open_with(&path, &settings(), &next).unwrap();
        let conn = store.lock();
        assert_eq!(schema_version(&conn).unwrap(), latest + 1);
        let added: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
                [&FX.migration.next_table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(added, 1);
        drop(conn);
        let ids: Vec<_> = (store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap())
        .into_iter()
        .map(|g| g.id)
        .collect();
        assert_eq!(ids, [id]);
    }

    #[test]
    fn grants_refuse_a_newer_schema_without_touching_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = DataLayout::new(tmp.path()).permissions_db();
        drop(open(tmp.path()));
        let latest = migrations(PERMISSIONS_SQL).unwrap().last().unwrap().0;
        let newer = latest + 1;
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("PRAGMA user_version = {newer}"))
            .unwrap();
        let err = PermissionStore::open(&DataLayout::new(tmp.path()), &settings()).unwrap_err();
        assert!(err.to_string().contains("newer"), "{err}");
        let conn = Connection::open(&path).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), newer);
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

    /// A saved grant counts for the configured lifetime from when it was issued. Saving it
    /// again while it is in force returns the same id. At the end of that lifetime the list
    /// drops it, and saving it again records a new grant.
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

    /// Only grants still in force survive a restart; a revoked or disconnected one never comes
    /// back.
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
        drop(store);

        let store = open(tmp.path());
        let saved = store
            .list(&FX.turn.owner, &FX.turn.host, FX.now_ms)
            .unwrap();
        assert_eq!(saved.iter().map(|g| &g.id).collect::<Vec<_>>(), [&kept]);
        assert_eq!(
            store
                .lookup(&FX.turn.owner, &FX.turn.host, FX.now_ms)
                .unwrap()
                .len(),
            1
        );
    }

    /// A read grant gives the policy no edit authority, and the store will not dispatch an edit
    /// on it.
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
        let begun = store.begin(
            &edit,
            &assessment.category,
            &as_action,
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(refused(begun), Code::GrantMismatch);
    }

    /// The chat database is untouched: no permission table is ever created in it, and its
    /// contents are the same before and after the permission store is used.
    #[test]
    fn grants_leave_the_chat_store_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(tmp.path());
        layout.create_dirs().unwrap();
        let chat_settings = Settings::defaults().engine().store.clone();
        let objects = || -> Vec<(String, String)> {
            let conn = Connection::open(layout.db()).unwrap();
            let mut stmt = conn
                .prepare("SELECT name, sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let chat = crate::store::Store::open(&layout.db(), &chat_settings).unwrap();
        let counts = chat.counts().unwrap();
        drop(chat);
        let before = objects();

        let store = PermissionStore::open(&layout, &settings()).unwrap();
        let id = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let send = op("send-1", "send");
        let category = assess(&send).category;
        store
            .begin(
                &send,
                &category,
                &[(Kind::Action, Authority::Grant(id))],
                store.policy_version(),
                FX.now_ms,
            )
            .unwrap();
        let permit = store
            .claim_dispatch(send.id(), send.digest(), FX.now_ms)
            .unwrap();
        store
            .record_outcome(
                permit.operation(),
                &Outcome::Completed { provider_ref: None },
                FX.now_ms,
            )
            .unwrap();
        drop(store);

        assert_eq!(objects(), before);
        let names: Vec<_> = before.iter().map(|(name, _)| name.as_str()).collect();
        for table in ["grants", "operations", "authorities", "audit"] {
            assert!(!names.contains(&table), "{table} is in the chat store");
        }
        let chat = crate::store::Store::open(&layout.db(), &chat_settings).unwrap();
        assert_eq!(chat.counts().unwrap(), counts);
        assert_ne!(layout.permissions_db(), layout.db());
        for mount in layout.runtime_folders() {
            assert!(!layout.permissions_db().starts_with(mount));
        }
    }
}
