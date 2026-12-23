//! SQLite store: the canonical record log, its projections (conversations, turns), settings and
//! the local-only runtime-session map.
//!
//! - One `Mutex<Connection>` inside; every method takes `&self` and may wait for that lock, so
//!   callers keep it off UI threads. Views read saved chats through the engine's
//!   [`HistoryRequest`](crate::api::HistoryRequest)s instead.
//! - WAL, `synchronous=FULL`, `foreign_keys=ON`.
//! - Every write that adds records runs in one transaction that also updates the projections.
//!   [`Store::subscribe`] fires only after that transaction has committed, in commit order (the
//!   lock is held until the records are announced, so the feed never reorders seqs).
//! - `seq` is per origin and contiguous from 1; [`Store::insert_remote`] accepts only the next seq.
//! - Record bodies over [`max_body_bytes`] are rejected, local or remote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use data_encoding::HEXLOWER;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::api::{
    ConversationHistory, ConversationSummary, ConversationTurn, StoreCounts, ToolView,
};
use crate::config::StoreSettings;
use crate::contracts::{SCHEDULES_SQL, STORAGE, STORE_SQL};
use crate::record::{ConversationBody, Record, RecordBody, RecordKind, TurnBody, max_body_bytes};
use crate::runtime_names::RuntimeKind;
use crate::schedule::RunState;

pub(crate) mod schedules;

/// Keys of the `settings` table (`settings_keys` in `config/contracts/storage.json`).
pub mod settings_keys {
    use crate::contracts::STORAGE;

    pub fn selected_runtime() -> &'static str {
        &STORAGE.settings_keys.selected_runtime
    }

    pub fn name() -> &'static str {
        &STORAGE.settings_keys.name
    }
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
            user_text: turn.user_text,
            assistant_text: turn.assistant_text,
            runtime: turn.runtime,
            scheduled: turn.scheduled.is_some(),
            tool_activity: turn.tool_activity.into_iter().map(ToolView::from).collect(),
        }
    }
}

pub struct Store {
    conn: Mutex<Connection>,
    feed: broadcast::Sender<Record>,
    path: PathBuf,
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
    pub fn open(path: &Path, settings: &StoreSettings) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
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
        })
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
                let record = schedules::finish_in(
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
                kind: kind.parse()?,
                body: serde_json::from_str(&body)?,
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

    pub fn history_summaries(&self) -> Result<Vec<ConversationSummary>> {
        Ok(self.conversations()?.into_iter().map(Into::into).collect())
    }

    /// One saved chat as the UI shows it: its title (if its record is held) and its visible
    /// turns in canonical order, read under one lock in one read transaction so they agree.
    pub fn history(&self, conversation_id: &str) -> Result<ConversationHistory> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let title = tx
            .prepare_cached("SELECT title FROM conversations WHERE id = ?1")?
            .query_row([conversation_id], |r| r.get(0))
            .optional()?;
        let turns = turn_rows_in(&tx, conversation_id)?;
        tx.finish()?;
        Ok(ConversationHistory {
            conversation_id: conversation_id.to_owned(),
            title,
            turns: turns.into_iter().map(Into::into).collect(),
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

    /// The peers the owner added, sorted by ID.
    pub fn peers(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut rows = conn.prepare("SELECT id FROM peers ORDER BY id")?;
        let ids = rows
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Save a peer. Saving one already saved changes nothing.
    pub fn add_peer(&self, id: &str) -> Result<()> {
        self.lock()
            .execute("INSERT OR IGNORE INTO peers(id) VALUES (?1)", [id])
            .context("saving the peer")?;
        Ok(())
    }

    /// Forget a peer. Forgetting one that was never saved changes nothing.
    pub fn remove_peer(&self, id: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM peers WHERE id = ?1", [id])
            .context("forgetting the peer")?;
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
    /// Returns whether any cached session was invalidated.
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
        let mut invalidated = 0;
        if changed {
            invalidated = tx.execute(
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
        Ok(invalidated > 0)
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

fn cursor_in(conn: &Connection, origin: &str) -> Result<u64> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM records WHERE origin = ?1",
        [origin],
        |r| r.get(0),
    )?;
    Ok(seq as u64)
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
            turn: serde_json::from_str(&r.get::<_, String>(0)?)?,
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

/// Multiple operations can establish a new conversation (including a tool before its turn ends).
fn append_conversation_if_absent(
    tx: &Transaction<'_>,
    origin: &str,
    conversation: &ConversationBody,
) -> Result<Option<Record>> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=?1)",
        [&conversation.id],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(None);
    }
    Ok(Some(append_in(
        tx,
        origin,
        RecordKind::Conversation,
        &conversation.id,
        serde_json::to_value(conversation)?,
    )?))
}

fn append_in(
    tx: &Transaction<'_>,
    origin: &str,
    kind: RecordKind,
    id: &str,
    body: serde_json::Value,
) -> Result<Record> {
    let record = Record {
        id: id.to_string(),
        origin: origin.to_string(),
        seq: cursor_in(tx, origin)? + 1,
        kind,
        body,
    };
    insert_in(tx, &record)?;
    Ok(record)
}

fn insert_in(tx: &Transaction<'_>, record: &Record) -> Result<()> {
    let body_text = serde_json::to_string(&record.body)?;
    if body_text.len() > max_body_bytes() {
        bail!(
            "record {} is too large ({} bytes; the limit is {})",
            record.id,
            body_text.len(),
            max_body_bytes()
        );
    }
    let body = record.decode()?;
    tx.execute(
        "INSERT INTO records(id, origin, seq, kind, body) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            record.id,
            record.origin,
            record.seq as i64,
            record.kind.as_str(),
            body_text
        ],
    )
    .with_context(|| {
        format!(
            "storing record {} ({}#{})",
            record.id, record.origin, record.seq
        )
    })?;
    match body {
        RecordBody::Conversation(c) => {
            tx.execute(
                "INSERT INTO conversations(id, title, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, MAX(?3, COALESCE(
                    (SELECT MAX(completed_at_ms) FROM turns WHERE conversation_id = ?1), ?3)))",
                params![c.id, c.title, c.created_at_ms],
            )
            .with_context(|| format!("projecting conversation {}", c.id))?;
        }
        RecordBody::Schedule(s) => schedules::project_schedule(tx, &s)?,
        RecordBody::Run(e) => schedules::project_run(tx, record, &e)?,
        RecordBody::Turn(t) => {
            tx.execute(
                "INSERT INTO turns(id, conversation_id, parent_turn_id, runtime, model, user_text,
                                   assistant_text, started_at_ms, completed_at_ms, origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    t.id,
                    t.conversation_id,
                    t.parent_turn_id,
                    t.runtime.as_str(),
                    t.model,
                    t.user_text,
                    t.assistant_text,
                    t.started_at_ms,
                    t.completed_at_ms,
                    record.origin
                ],
            )
            .with_context(|| format!("projecting turn {}", t.id))?;
            tx.execute(
                "UPDATE conversations SET updated_at_ms = MAX(updated_at_ms, ?2) WHERE id = ?1",
                params![t.conversation_id, t.completed_at_ms],
            )?;
        }
    }
    Ok(())
}
