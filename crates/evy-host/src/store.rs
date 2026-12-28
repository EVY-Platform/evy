//! SQLite store: the canonical record log, its projections (conversations, turns), settings and
//! the local-only runtime-session map and waiting messages.
//!
//! - One `Mutex<Connection>` inside; every method takes `&self` and may wait for that lock, so
//!   callers keep it off UI threads. Views read saved chats through the engine's
//!   [`HistoryRequest`](crate::api::HistoryRequest)s instead.
//! - WAL, `synchronous=FULL`, `foreign_keys=ON`.
//! - Every write that adds records runs in one transaction that also updates the projections.
//!   [`Store::subscribe`] fires only after that transaction has committed, in commit order (the
//!   lock is held until the records are announced, so the feed never reorders seqs).
//! - `seq` is per origin and contiguous from 1; [`Store::insert_remote`] accepts only the next seq.
//! - Record bodies over [`max_body_bytes`](evy_contracts::record::max_body_bytes) are rejected, local or remote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use data_encoding::HEXLOWER;
use evy_contracts::record::{ConversationBody, Record, RecordKind, TurnBody};
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::schedule::RunState;
use evy_contracts::{SCHEDULES_SQL, STORAGE, STORE_SQL};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::api::{
    ConversationHistory, ConversationSummary, ConversationTurn, StoreCounts, ToolView,
};
use crate::config::StoreSettings;

mod columns;
mod log;
mod message_rows;
mod messages;
pub(crate) mod operations;
mod programs;
pub(crate) mod projection;
pub(crate) mod schedules;
mod tool_updates;
mod waiting;

use columns::{stored, unreadable};
use log::{append_conversation_if_absent, append_in, cursor_in, finish_in, insert_in};
use message_rows::{message_only_in, messages_in};

/// Keys of the `settings` table (`settings_keys` in `config/contracts/storage.json`).
pub mod settings_keys {
    use evy_contracts::STORAGE;
    use evy_contracts::runtime_names::RuntimeKind;

    pub fn selected_runtime() -> &'static str {
        &STORAGE.settings_keys.selected_runtime
    }

    pub(crate) fn standing_in() -> &'static str {
        &STORAGE.settings_keys.standing_in
    }

    pub fn name() -> &'static str {
        &STORAGE.settings_keys.name
    }

    /// What the profile of `kind` was last given to chat with. None is saved: the local model.
    pub fn chat_model(kind: RuntimeKind) -> String {
        let prefix = &STORAGE.settings_keys.chat_model_prefix;
        format!("{prefix}{}", kind.as_str())
    }

    pub fn model_pair() -> &'static str {
        &STORAGE.settings_keys.model_pair
    }

    pub(crate) fn model_copies() -> &'static str {
        &STORAGE.settings_keys.model_copies
    }

    pub(crate) fn model_downloads() -> &'static str {
        &STORAGE.settings_keys.model_downloads
    }

    pub(crate) fn google_account() -> &'static str {
        &STORAGE.settings_keys.google_account
    }
}

/// Whether `error` came from the database, and not from something the store refuses to do.
pub(crate) fn database_failed(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(<dyn std::error::Error>::is::<rusqlite::Error>)
}

/// Whether the database took a record of another computer for a wrong one, such as a second one with
/// its id: that is no failure of the store.
pub(crate) fn record_refused(error: &anyhow::Error) -> bool {
    let mut causes = error
        .chain()
        .filter_map(<dyn std::error::Error>::downcast_ref);
    causes.any(|cause: &rusqlite::Error| {
        cause.sqlite_error().is_some_and(|e| {
            e.code == ErrorCode::ConstraintViolation
                // A trigger is not a rule about records.
                && e.extended_code.get() != rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
        })
    })
}

/// The native session a runtime holds for a conversation (local only, never synced).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSession {
    pub conversation_id: String,
    pub runtime: RuntimeKind,
    /// Native session id (`session/new` result or the `evy-<uuid>` an import used).
    pub session_id: String,
    /// [`Store::history_hash`] of the ordered turn IDs the native session contains.
    pub seen_hash: String,
    /// Set before a prompt is sent; cleared only by a commit that found nothing else arrived.
    pub dirty: bool,
}

impl RuntimeSession {
    /// Whether the native session holds exactly the turns of `history_hash`.
    pub(crate) fn holds(&self, history_hash: &str) -> bool {
        !self.dirty && self.seen_hash == history_hash
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    /// `seq` at or below the origin's cursor: already held.
    Duplicate,
    /// `seq` above `cursor + 1`; `expected` is the seq that would have been accepted.
    Gap {
        expected: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationRow {
    pub id: String,
    pub title: String,
    pub created_at_ms: i64,
    /// Latest of `created_at_ms` and its turns' `completed_at_ms`.
    pub updated_at_ms: i64,
    pub turn_count: u64,
}

/// A stored turn plus the host that created it (for the `from <host>` tag in the chat).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TurnRow {
    pub turn: TurnBody,
    pub origin: String,
}

impl From<ConversationRow> for ConversationSummary {
    fn from(row: ConversationRow) -> Self {
        ConversationSummary {
            id: row.id,
            title: row.title,
            updated_at_ms: row.updated_at_ms,
            turn_count: row.turn_count,
        }
    }
}

impl From<TurnRow> for ConversationTurn {
    fn from(row: TurnRow) -> Self {
        let TurnRow { turn, origin } = row;
        ConversationTurn {
            id: turn.id,
            origin,
            started_at_ms: turn.started_at_ms,
            user_text: turn.user_text,
            assistant_text: turn.assistant_text,
            runtime: turn.runtime,
            scheduled: turn.scheduled.is_some(),
            tool_activity: turn.tool_activity.into_iter().map(ToolView::from).collect(),
            steering: turn.steering,
        }
    }
}

pub struct Store {
    conn: Mutex<Connection>,
    feed: broadcast::Sender<Record>,
    path: PathBuf,
    /// Dropped last, when the connection is closed.
    closed: DropGuard,
}

fn tables(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
}

/// Whether the file at `path` is a database with something in it: not absent, not empty and not a
/// database without tables, as an interrupted creation leaves. Fails on a damaged one.
pub(crate) fn holds_tables(path: &Path) -> Result<bool> {
    let looking = || format!("looking into {}", path.display());
    if !path.try_exists().with_context(looking)? {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(path, existing_only()).with_context(looking)?;
    Ok(tables(&conn).with_context(looking)? != 0)
}

/// Opens the database at `path`, unless it is absent or holds nothing. The file is left as it is.
pub(crate) fn connect_existing(path: &Path) -> Result<Connection> {
    let opening = || format!("opening {}", path.display());
    let conn = Connection::open_with_flags(path, existing_only()).with_context(opening)?;
    let found = tables(&conn).with_context(opening)?;
    ensure!(found != 0, "{} holds nothing", path.display());
    Ok(conn)
}

/// [`Connection::open`]'s flags, without the one that creates the file.
fn existing_only() -> OpenFlags {
    OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE
}

/// Set each of `pragmas` on the database at `path`, in order.
pub(crate) fn set_pragmas(
    conn: &mut Connection,
    pragmas: &[(String, String)],
    path: &Path,
    busy_timeout: Duration,
) -> Result<()> {
    for (pragma, value) in pragmas {
        set_pragma(conn, pragma, value, busy_timeout)
            .with_context(|| format!("setting {pragma} on {}", path.display()))?;
    }
    Ok(())
}

/// Set `pragma`, waiting up to `busy_timeout` for another connection that is writing.
///
/// Switching to WAL upgrades a read transaction to a write one, and SQLite reports that as busy
/// at once instead of applying the connection's busy timeout. It cannot run inside a transaction
/// either, so wait for the other writer with an immediate one, which does honour the timeout, and
/// try again.
fn set_pragma(
    conn: &mut Connection,
    pragma: &str,
    value: &str,
    busy_timeout: Duration,
) -> rusqlite::Result<()> {
    let started = Instant::now();
    loop {
        match conn.pragma_update(None, pragma, value) {
            Err(e)
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < busy_timeout =>
            {
                conn.transaction_with_behavior(TransactionBehavior::Immediate)?
                    .rollback()?;
            }
            done => return done,
        }
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Creates the store at `path`, where no store may be: a file with tables is refused.
    pub fn create(path: &Path, settings: &StoreSettings) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        ensure!(
            tables(&conn)? == 0,
            "{} already holds a store",
            path.display()
        );
        Self::ready(conn, path, settings)
    }

    /// Opens the store that is at `path`, and refuses a file that is not there or holds nothing. A
    /// table of the packaged schema that it lacks is added.
    pub fn open_existing(path: &Path, settings: &StoreSettings) -> Result<Store> {
        Self::ready(connect_existing(path)?, path, settings)
    }

    /// [`Self::open_existing`], or [`Self::create`] when there is nothing yet.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open(path: &Path, settings: &StoreSettings) -> Result<Store> {
        if holds_tables(path)? {
            Self::open_existing(path, settings)
        } else {
            Self::create(path, settings)
        }
    }

    fn ready(mut conn: Connection, path: &Path, settings: &StoreSettings) -> Result<Store> {
        conn.busy_timeout(settings.busy_timeout)?;
        set_pragmas(&mut conn, &STORAGE.pragmas, path, settings.busy_timeout)?;
        conn.execute_batch(STORE_SQL)
            .context("creating the store schema")?;
        conn.execute_batch(SCHEDULES_SQL)
            .context("creating schedule projections")?;
        let (feed, _) = broadcast::channel(settings.subscribe_capacity);
        Ok(Store {
            conn: Mutex::new(conn),
            feed,
            path: path.to_path_buf(),
            closed: CancellationToken::new().drop_guard(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Cancelled once the last user of this store let go of it and its files are closed.
    pub(crate) fn closed(&self) -> CancellationToken {
        self.closed.token().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave a half-applied transaction (it rolls back
        // on drop), so a poisoned lock is still safe to use.
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Run `f` in one immediate transaction; on success commit, then announce the records it
    /// returned (still under the lock, so the feed keeps commit order).
    fn write<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<(T, Vec<Record>)>,
    ) -> Result<(T, Vec<Record>)> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (value, records) = f(&tx)?;
        tx.commit().context("committing")?;
        for r in &records {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "without a subscriber there is nobody to tell: a later one reads the store"
            )]
            let _ = self.feed.send(r.clone());
        }
        drop(conn);
        Ok((value, records))
    }

    /// Append a record created on this host: assigns the next seq for `origin`, updates the
    /// projection, one transaction. `id` must equal the body's id.
    pub fn append_local(
        &self,
        origin: &str,
        kind: RecordKind,
        id: &str,
        body: serde_json::Value,
    ) -> Result<Record> {
        let (record, _) = self.write(|tx| {
            let r = append_in(tx, origin, kind, id, body)?;
            Ok((r.clone(), vec![r]))
        })?;
        Ok(record)
    }

    /// Atomic turn commit: conversation record (only if nothing has saved it yet) + turn record +
    /// projections + runtime-session update.
    ///
    /// `base` is the ordered turn IDs captured at admission. The session row of the turn's
    /// conversation and runtime is set to `session_id` and becomes clean with
    /// `seen_hash = history_hash(base + [turn.id])` only if the conversation's ordered turn IDs are
    /// exactly that after the insert; otherwise it is written dirty. Returns the new records
    /// (conversation first).
    ///
    /// The messages that waited for this turn or steered it stop waiting (`waiting_prompts`).
    ///
    /// A scheduled turn also records its dispatch as completed, so `version` is the schedule
    /// version this host claimed.
    pub fn commit_turn(
        &self,
        origin: &str,
        conversation: Option<&ConversationBody>,
        turn: &TurnBody,
        base: &[String],
        session_id: &str,
        version: Option<&str>,
    ) -> Result<Vec<Record>> {
        if turn.scheduled.is_some() != version.is_some() {
            bail!("scheduled turns require the dispatched schedule version");
        }
        if let Some(c) = conversation
            && c.id != turn.conversation_id
        {
            bail!(
                "conversation {} is not the turn's conversation {}",
                c.id,
                turn.conversation_id
            );
        }
        let ((), records) = self.write(|tx| {
            let mut records = Vec::with_capacity(2);
            if let Some(c) = conversation {
                records.extend(append_conversation_if_absent(tx, origin, c)?);
            }
            records.push(append_in(
                tx,
                origin,
                RecordKind::Turn,
                &turn.id,
                serde_json::to_value(turn)?,
            )?);

            if let Some((occurrence, version)) = turn.scheduled.as_ref().zip(version) {
                let record = finish_in(
                    tx,
                    origin,
                    occurrence,
                    version,
                    RunState::Completed {
                        turn_id: turn.id.clone(),
                    },
                    turn.completed_at_ms,
                )?;
                records.push(record.context("the scheduled dispatch is not open on this host")?);
            }
            settle_waiting_in(tx, &turn.id)?;
            let mut expected = base.to_vec();
            expected.push(turn.id.clone());
            let actual = turn_ids_in(tx, &turn.conversation_id)?;
            put_session_in(
                tx,
                &RuntimeSession {
                    conversation_id: turn.conversation_id.clone(),
                    runtime: turn.runtime,
                    session_id: session_id.to_owned(),
                    seen_hash: Store::history_hash(&expected),
                    dirty: actual != expected,
                },
            )?;
            Ok(((), records))
        })?;
        Ok(records)
    }

    /// Insert a record received from a peer. Accepted only when `seq == cursor(origin) + 1`; a
    /// lower seq is `Duplicate`, a higher one is `Gap`. Accepted records update the projections and
    /// are announced on the commit feed. A malformed or oversized record is an error.
    pub fn insert_remote(&self, record: &Record) -> Result<InsertOutcome> {
        let (outcome, _) = self.write(|tx| {
            let cursor = cursor_in(tx, &record.origin)?;
            if record.seq <= cursor {
                return Ok((InsertOutcome::Duplicate, vec![]));
            }
            if record.seq > cursor + 1 {
                return Ok((
                    InsertOutcome::Gap {
                        expected: cursor + 1,
                    },
                    vec![],
                ));
            }
            insert_in(tx, record)?;
            Ok((InsertOutcome::Inserted, vec![record.clone()]))
        })?;
        Ok(outcome)
    }

    /// Fires after every committed record, local or remote, in commit order. Sync and the engine
    /// both listen.
    pub fn subscribe(&self) -> broadcast::Receiver<Record> {
        self.feed.subscribe()
    }

    /// The conversation's turn IDs in canonical order (`completed_at_ms`, then `id`).
    pub fn turn_ids(&self, conversation_id: &str) -> Result<Vec<String>> {
        turn_ids_in(&self.lock(), conversation_id)
    }

    /// SHA-256 (hex) over the ordered turn IDs, each followed by `\n`.
    pub fn history_hash(ids: &[String]) -> String {
        let mut h = Sha256::new();
        for id in ids {
            h.update(id.as_bytes());
            h.update(b"\n");
        }
        HEXLOWER.encode(&h.finalize())
    }

    /// origin → last contiguous seq held.
    pub fn cursors(&self) -> Result<BTreeMap<String, u64>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare_cached("SELECT origin, MAX(seq) FROM records GROUP BY origin")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (origin, seq) = row?;
            out.insert(origin, seq as u64);
        }
        Ok(out)
    }

    pub fn records_after(&self, origin: &str, seq: u64, limit: usize) -> Result<Vec<Record>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT id, origin, seq, kind, body FROM records
             WHERE origin = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let limit = limit.min(i64::MAX as usize) as i64;
        let rows = stmt.query_map(params![origin, seq as i64, limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, origin, seq, kind, body) = row?;
            out.push(Record {
                id,
                origin,
                seq: seq as u64,
                kind: kind.parse().map_err(unreadable)?,
                body: stored(&body)?,
            });
        }
        Ok(out)
    }

    pub fn conversations(&self) -> Result<Vec<ConversationRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT c.id, c.title, c.created_at_ms, c.updated_at_ms,
                    (SELECT COUNT(*) FROM visible_turns t WHERE t.conversation_id = c.id)
             FROM conversations c ORDER BY c.updated_at_ms DESC, c.id DESC",
        )?;
        let rows = stmt.query_map([], conversation_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn conversation(&self, id: &str) -> Result<Option<ConversationRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT c.id, c.title, c.created_at_ms, c.updated_at_ms,
                    (SELECT COUNT(*) FROM visible_turns t WHERE t.conversation_id = c.id)
             FROM conversations c WHERE c.id = ?1",
        )?;
        Ok(stmt.query_row([id], conversation_row).optional()?)
    }

    /// Every saved chat, and every one that only has messages of EVY, most recently updated first.
    pub fn history_summaries(&self) -> Result<Vec<ConversationSummary>> {
        let saved = self.conversations()?.into_iter().map(Into::into);
        let mut all: Vec<ConversationSummary> = saved.collect();
        all.extend(message_only_in(&self.lock())?);
        all.sort_by(|a, b| (b.updated_at_ms, &b.id).cmp(&(a.updated_at_ms, &a.id)));
        Ok(all)
    }

    /// One saved chat as the UI shows it: its title (if its record is held), its visible turns in
    /// canonical order and what EVY said in it, read under one lock in one read transaction so they agree.
    pub fn history(&self, conversation_id: &str) -> Result<ConversationHistory> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let title = tx
            .prepare_cached("SELECT title FROM conversations WHERE id = ?1")?
            .query_row([conversation_id], |r| r.get(0))
            .optional()?;
        let turns = turn_rows_in(&tx, conversation_id)?;
        let messages = messages_in(&tx, conversation_id)?;
        tx.finish()?;
        Ok(ConversationHistory {
            conversation_id: conversation_id.to_owned(),
            title,
            turns: turns.into_iter().map(Into::into).collect(),
            messages,
        })
    }

    pub fn turns(&self, conversation_id: &str) -> Result<Vec<TurnBody>> {
        Ok(self
            .turn_rows(conversation_id)?
            .into_iter()
            .map(|r| r.turn)
            .collect())
    }

    pub fn turn_rows(&self, conversation_id: &str) -> Result<Vec<TurnRow>> {
        turn_rows_in(&self.lock(), conversation_id)
    }

    pub fn counts(&self) -> Result<StoreCounts> {
        let conn = self.lock();
        let count = |table: &str| -> Result<u64> {
            let n: i64 =
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            Ok(n as u64)
        };
        Ok(StoreCounts {
            conversations: count("conversations")?,
            turns: count("turns")?,
            records: count("records")?,
            runtime_sessions: count("runtime_sessions")?,
        })
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .with_context(|| format!("saving setting {key}"))?;
        Ok(())
    }

    pub fn remove_setting(&self, key: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM settings WHERE key = ?1", [key])
            .with_context(|| format!("removing setting {key}"))?;
        Ok(())
    }

    pub fn runtime_session(
        &self,
        conversation_id: &str,
        runtime: RuntimeKind,
    ) -> Result<Option<RuntimeSession>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT session_id, seen_hash, dirty FROM runtime_sessions
                 WHERE conversation_id = ?1 AND runtime = ?2",
                params![conversation_id, runtime.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((session_id, seen_hash, dirty)) = row else {
            return Ok(None);
        };
        Ok(Some(RuntimeSession {
            conversation_id: conversation_id.to_string(),
            runtime,
            session_id,
            seen_hash,
            dirty: match dirty {
                0 => false,
                1 => true,
                other => bail!("runtime_sessions.dirty is {other}, not 0 or 1"),
            },
        }))
    }

    pub fn put_runtime_session(&self, s: &RuntimeSession) -> Result<()> {
        put_session_in(&self.lock(), s)
    }

    /// Record the model identity `digest` that `runtime`'s cached sessions are for. When the
    /// recorded one differs or is absent (the owner changed the model, or edited the setting),
    /// every session of that runtime is marked dirty in the same transaction, so none is reused
    /// for another model. Local only: settings never sync.
    /// Returns whether the model is another than the recorded one.
    pub fn reconcile_runtime_identity(
        &self,
        runtime: RuntimeKind,
        key: &str,
        digest: &str,
    ) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        let changed = recorded.as_deref() != Some(digest);
        if changed {
            tx.execute(
                "UPDATE runtime_sessions SET dirty = 1 WHERE runtime = ?1 AND dirty = 0",
                params![runtime.as_str()],
            )?;
            tx.execute(
                "INSERT INTO settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, digest],
            )
            .with_context(|| format!("saving setting {key}"))?;
        }
        tx.commit().context("committing")?;
        Ok(changed)
    }

    /// Set `dirty` on an existing row; a no-op if there is none.
    pub fn mark_runtime_session_dirty(
        &self,
        conversation_id: &str,
        runtime: RuntimeKind,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE runtime_sessions SET dirty = 1 WHERE conversation_id = ?1 AND runtime = ?2",
            params![conversation_id, runtime.as_str()],
        )?;
        Ok(())
    }
}

fn conversation_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ConversationRow> {
    Ok(ConversationRow {
        id: r.get(0)?,
        title: r.get(1)?,
        created_at_ms: r.get(2)?,
        updated_at_ms: r.get(3)?,
        turn_count: r.get::<_, i64>(4)? as u64,
    })
}

fn turn_rows_in(conn: &Connection, conversation_id: &str) -> Result<Vec<TurnRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT records.body, t.origin FROM visible_turns t JOIN records ON records.id=t.id
         WHERE t.conversation_id = ?1 ORDER BY t.completed_at_ms, t.id",
    )?;
    let mut rows = stmt.query([conversation_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(TurnRow {
            turn: stored(&r.get::<_, String>(0)?)?,
            origin: r.get(1)?,
        });
    }
    Ok(out)
}

fn turn_ids_in(conn: &Connection, conversation_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM visible_turns WHERE conversation_id = ?1 ORDER BY completed_at_ms, id",
    )?;
    let ids = stmt.query_map([conversation_id], |r| r.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Removes the waiting messages that are part of the turn `turn_id`, and what it asked to do.
fn settle_waiting_in(conn: &Connection, turn_id: &str) -> Result<()> {
    conn.execute("DELETE FROM waiting_prompts WHERE turn_id = ?1", [turn_id])
        .context("removing the messages of an ended turn")?;
    conn.execute("DELETE FROM task_operations WHERE turn_id = ?1", [turn_id])
        .context("removing the steps of an ended turn")?;
    Ok(())
}

fn put_session_in(conn: &Connection, s: &RuntimeSession) -> Result<()> {
    conn.execute(
        "INSERT INTO runtime_sessions(conversation_id, runtime, session_id, seen_hash, dirty)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conversation_id, runtime) DO UPDATE SET
            session_id = excluded.session_id, seen_hash = excluded.seen_hash,
            dirty = excluded.dirty",
        params![
            s.conversation_id,
            s.runtime.as_str(),
            s.session_id,
            s.seen_hash,
            i64::from(s.dirty)
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sync reads these rows for another computer. One it cannot read must stop EVY, not end every
    /// session with that computer.
    #[test]
    fn a_record_of_a_kind_evy_never_writes_is_a_failure_of_the_database() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("evy.db");
        let store =
            Store::open(&path, &crate::config::Settings::defaults().engine().store).unwrap();
        let written = Connection::open(&path).unwrap().execute(
            "INSERT INTO records(id, origin, seq, kind, body) VALUES ('r', 'o', 1, 'letter', '{}')",
            [],
        );
        assert_eq!(written.unwrap(), 1);
        let error = store.records_after("o", 0, 1).unwrap_err();
        assert!(database_failed(&error), "{error:#}");
        assert!(!record_refused(&error), "{error:#}");
    }
}
