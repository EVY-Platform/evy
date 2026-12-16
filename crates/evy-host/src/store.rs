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
//! - Record bodies over [`max_body_bytes`](crate::record::max_body_bytes) are rejected, local or remote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use data_encoding::HEXLOWER;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::api::{ConversationHistory, ConversationSummary, ConversationTurn};
use crate::config::StoreSettings;
use crate::contracts::{SCHEDULES_SQL, STORAGE, STORE_SQL};
use crate::record::{ConversationBody, Record, RecordBody, RecordKind, TurnBody, max_body_bytes};
use crate::runtime::RuntimeKind;
use crate::schedule::RunState;

mod schedules;

/// Keys of the `settings` table (`settings_keys` in `config/contracts/storage.json`).
pub mod settings_keys {
    use crate::contracts::STORAGE;

    /// A runtime id (`RuntimeKind::as_str`).
    pub fn selected_runtime() -> &'static str {
        &STORAGE.settings_keys.selected_runtime
    }

    /// JSON array of allowlisted peer host IDs.
    pub fn peers() -> &'static str {
        &STORAGE.settings_keys.peers
    }

    /// Host display name.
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
            tool_activity: turn.tool_activity,
        }
    }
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
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Open (or create) the database at `path`, creating its parent directory if needed.
    pub fn open(path: &Path, settings: &StoreSettings) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(settings.busy_timeout)?;
        for (pragma, value) in &STORAGE.pragmas {
            conn.pragma_update(None, pragma, value)?;
        }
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

    /// The chat list the UI shows, most recently updated first.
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

#[cfg(test)]
mod compat_tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::config::Settings;

    fn golden(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    /// A fresh store has exactly the objects, with the exact SQL, that the starting revision
    /// created (`config/fixtures/host/compat/storage.json`).
    #[test]
    fn fresh_schema_matches_the_recorded_objects() {
        let golden = golden(include_str!(
            "../../../config/fixtures/host/compat/storage.json"
        ));
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(
            &tmp.path().join("evy.db"),
            &Settings::defaults().engine().store,
        )
        .unwrap();
        let conn = store.lock();
        let mut stmt = conn
            .prepare("SELECT name, type, tbl_name, sql FROM sqlite_master WHERE sql IS NOT NULL")
            .unwrap();
        let objects: serde_json::Map<String, Value> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    json!({"type": row.get::<_, String>(1)?, "table": row.get::<_, String>(2)?,
                           "sql": row.get::<_, String>(3)?}),
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(Value::Object(objects), golden["sqlite_master"]["objects"]);
        for (pragma, value) in &STORAGE.pragmas {
            assert_eq!(golden["pragmas"][pragma], value.as_str(), "{pragma}");
        }
        let keys = &golden["settings_keys"];
        assert_eq!(settings_keys::selected_runtime(), keys["SELECTED_RUNTIME"]);
        assert_eq!(settings_keys::peers(), keys["PEERS"]);
        assert_eq!(settings_keys::name(), keys["NAME"]);
    }

    /// A store written by the starting revision reopens with every record, projection, setting,
    /// session and schedule intact (`config/fixtures/host/compat/legacy_seed.{sql,json}`).
    #[test]
    fn legacy_store_reopens_unchanged() {
        let want = golden(include_str!(
            "../../../config/fixtures/host/compat/legacy_seed.json"
        ));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("evy.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(include_str!(
                "../../../config/fixtures/host/compat/legacy_seed.sql"
            ))
            .unwrap();
        let store = Store::open(&path, &Settings::defaults().engine().store).unwrap();
        let origin = want["inputs"]["origin"].as_str().unwrap();

        let counts = store.counts().unwrap();
        let expected = &want["store_counts"];
        assert_eq!(counts.conversations, expected["conversations"]);
        assert_eq!(counts.turns, expected["turns"]);
        assert_eq!(counts.records, expected["records"]);
        assert_eq!(counts.runtime_sessions, expected["runtime_sessions"]);

        let conversation_id = want["conversation"]["id"].as_str().unwrap();
        let conversation = store.conversation(conversation_id).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&conversation).unwrap(),
            want["conversation"]
        );
        assert_eq!(json!(store.turns(conversation_id).unwrap()), want["turns"]);
        let ids = store.turn_ids(conversation_id).unwrap();
        assert_eq!(json!(ids), want["turn_ids_visible"]);
        assert_eq!(Store::history_hash(&ids), want["history_hash_turn_1_2"]);

        for (key, value) in want["settings"].as_object().unwrap() {
            assert_eq!(
                store.get_setting(key).unwrap().as_deref(),
                value.as_str(),
                "{key}"
            );
        }
        let session = &want["runtime_session"];
        let runtime: RuntimeKind = serde_json::from_value(session["runtime"].clone()).unwrap();
        let got = store
            .runtime_session(conversation_id, runtime)
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::to_value(&got).unwrap(), *session);
        assert_eq!(json!(store.cursors().unwrap()), want["cursors"]);

        assert_eq!(json!(store.schedules().unwrap()), want["schedules"]);
        let runs = store.runs().unwrap();
        assert_eq!(runs.len() as u64, want["runs_count"]);
        for expected in want["runs_by_occurrence"].as_array().unwrap() {
            let run = runs
                .iter()
                .find(|r| r.occurrence.due_ms == expected["due_ms"])
                .unwrap();
            assert_eq!(json!(run.state), expected["state"], "{expected}");
            assert_eq!(run.version, expected["version"]);
            assert_eq!(run.at_ms, expected["at_ms"]);
        }
        assert_eq!(
            json!(store.requested_runs().unwrap()),
            want["requested_runs"]
        );
        assert_eq!(
            json!(store.open_attempts(origin).unwrap()),
            want["open_attempts"]
        );
    }
}
