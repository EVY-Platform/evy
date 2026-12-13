//! SQLite store: the canonical record log, its projections (conversations, turns), settings and
//! the local-only runtime-session map.
//!
//! - One `Mutex<Connection>` inside; every method takes `&self` and is cheap enough to call from the
//!   UI thread.
//! - WAL, `synchronous=FULL`, `foreign_keys=ON`.
//! - Every write that adds records runs in one transaction that also updates the projections.
//!   [`Store::subscribe`] fires only after that transaction has committed, in commit order (the
//!   lock is held until the records are announced, so the feed never reorders seqs).
//! - `seq` is per origin and contiguous from 1; [`Store::insert_remote`] accepts only the next seq.
//! - Record bodies over [`MAX_BODY_BYTES`] are rejected, local or remote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::record::{ConversationBody, MAX_BODY_BYTES, Record, RecordBody, RecordKind, TurnBody};
use crate::runtime::RuntimeKind;
use crate::schedule::RunState;

mod schedules;

/// Capacity of the commit feed. A subscriber that falls this far behind gets `Lagged` (sync then
/// reconnects and resumes from durable cursors; the engine just reloads).
pub const SUBSCRIBE_CAPACITY: usize = 4096;

/// Keys of the `settings` table.
pub mod settings_keys {
    /// `"pi"` or `"hermes"` (`RuntimeKind::as_str`).
    pub const SELECTED_RUNTIME: &str = "selected_runtime";
    /// JSON array of allowlisted peer host IDs.
    pub const PEERS: &str = "peers";
    /// Host display name.
    pub const NAME: &str = "name";
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS records (
    id TEXT PRIMARY KEY, origin TEXT NOT NULL, seq INTEGER NOT NULL,
    kind TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(origin, seq));
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS turns (
    id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, parent_turn_id TEXT, runtime TEXT NOT NULL,
    model TEXT NOT NULL, user_text TEXT NOT NULL, assistant_text TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL, completed_at_ms INTEGER NOT NULL, origin TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS turns_by_conversation ON turns(conversation_id, completed_at_ms, id);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runtime_sessions (
    conversation_id TEXT NOT NULL, runtime TEXT NOT NULL, session_id TEXT NOT NULL,
    seen_hash TEXT NOT NULL, dirty INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (conversation_id, runtime));
";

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

/// Result of [`Store::insert_remote`].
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

/// One row of the sidebar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConversationRow {
    pub id: String,
    pub title: String,
    pub created_at_ms: i64,
    /// Latest of `created_at_ms` and its turns' `completed_at_ms`.
    pub updated_at_ms: i64,
    pub turn_count: u64,
}

/// A stored turn plus the host that created it (for the "from <host>" tag in the chat).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TurnRow {
    pub turn: TurnBody,
    /// Host ID of the origin host.
    pub origin: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StoreCounts {
    pub conversations: u64,
    pub turns: u64,
    pub records: u64,
    pub runtime_sessions: u64,
}

pub struct Store {
    conn: Mutex<Connection>,
    feed: broadcast::Sender<Record>,
    path: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &self.path).finish()
    }
}

impl Store {
    /// Open (or create) the database at `path`, creating its parent directory if needed.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)
            .context("creating the store schema")?;
        conn.execute_batch(schedules::SCHEMA)
            .context("creating schedule projections")?;
        let (feed, _) = broadcast::channel(SUBSCRIBE_CAPACITY);
        Ok(Store {
            conn: Mutex::new(conn),
            feed,
            path: path.to_path_buf(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave a half-applied transaction (it rolls back
        // on drop), so a poisoned lock is still safe to use.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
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
        let (_, records) = self.write(|tx| {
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
        hex::encode(h.finalize())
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

    /// Records of `origin` with seq above `seq`, ascending, at most `limit`.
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

    /// All conversations, most recently updated first.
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

    /// One conversation, if its record is held.
    pub fn conversation(&self, id: &str) -> Result<Option<ConversationRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT c.id, c.title, c.created_at_ms, c.updated_at_ms,
                    (SELECT COUNT(*) FROM visible_turns t WHERE t.conversation_id = c.id)
             FROM conversations c WHERE c.id = ?1",
        )?;
        Ok(stmt.query_row([id], conversation_row).optional()?)
    }

    /// The conversation's turns in canonical order.
    pub fn turns(&self, conversation_id: &str) -> Result<Vec<TurnBody>> {
        Ok(self
            .turn_rows(conversation_id)?
            .into_iter()
            .map(|r| r.turn)
            .collect())
    }

    /// The conversation's turns in canonical order, with their origin host.
    pub fn turn_rows(&self, conversation_id: &str) -> Result<Vec<TurnRow>> {
        let conn = self.lock();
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
        Ok(row.map(|(session_id, seen_hash, dirty)| RuntimeSession {
            conversation_id: conversation_id.to_string(),
            runtime,
            session_id,
            seen_hash,
            dirty: dirty != 0,
        }))
    }

    /// Insert or replace the row for `(s.conversation_id, s.runtime)`.
    pub fn put_runtime_session(&self, s: &RuntimeSession) -> Result<()> {
        put_session_in(&self.lock(), s)
    }

    /// Record the model identity `digest` that `runtime`'s cached sessions are for. When it
    /// differs from the recorded one (a missing key counts as `legacy`, the identity before
    /// identities were recorded), every session of that runtime is marked dirty in the same
    /// transaction, so none is reused for another model. Local only: settings never sync.
    /// Returns whether any cached session was invalidated.
    pub fn reconcile_runtime_identity(
        &self,
        runtime: RuntimeKind,
        key: &str,
        digest: &str,
        legacy: &str,
    ) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded: Option<String> = tx
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        let previous = recorded.as_deref().unwrap_or(legacy);
        let invalidated = if previous == digest {
            0
        } else {
            tx.execute(
                "UPDATE runtime_sessions SET dirty = 1 WHERE runtime = ?1 AND dirty = 0",
                params![runtime.as_str()],
            )?
        };
        if recorded.as_deref() != Some(digest) {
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
            s.dirty as i64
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

/// Next seq for `origin`, then [`insert_in`].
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

/// Validate, write the record row and apply its projection.
fn insert_in(tx: &Transaction<'_>, record: &Record) -> Result<()> {
    let body_text = serde_json::to_string(&record.body)?;
    if body_text.len() > MAX_BODY_BYTES {
        bail!(
            "record {} is too large ({} bytes; the limit is {MAX_BODY_BYTES})",
            record.id,
            body_text.len()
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
