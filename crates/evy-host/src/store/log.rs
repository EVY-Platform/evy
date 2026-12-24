//! The record log inside a transaction: every append and insert, each with its projections.

use anyhow::{Context, Result, bail};
use evy_contracts::record::{
    ConversationBody, Record, RecordBody, RecordKind, SteeringMessage, TurnBody, max_body_bytes,
};
use evy_contracts::schedule::{Occurrence, Run, RunEvent, RunState};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::projection::{SCHEDULE_QUERIES, STARTED, project_run, project_schedule};
use crate::fresh::new_id;

pub(super) fn cursor_in(conn: &Connection, origin: &str) -> Result<u64> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM records WHERE origin = ?1",
        [origin],
        |r| r.get(0),
    )?;
    Ok(seq as u64)
}

/// Multiple operations can establish a new conversation (including a tool before its turn ends).
pub(super) fn append_conversation_if_absent(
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

pub(super) fn append_in(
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

/// The body of `record` as it is stored.
fn body_text(record: &Record) -> Result<String> {
    let body_text = serde_json::to_string(&record.body)?;
    if body_text.len() > max_body_bytes() {
        bail!(
            "record {} is too large ({} bytes; the limit is {})",
            record.id,
            body_text.len(),
            max_body_bytes()
        );
    }
    Ok(body_text)
}

/// Adds `message` to the turn `turn_id`. Returns its record, if that turn is saved.
pub(super) fn add_steering_in(
    tx: &Transaction<'_>,
    turn_id: &str,
    message: &SteeringMessage,
) -> Result<Option<Record>> {
    let saved = tx
        .query_row(
            "SELECT origin, seq, body FROM records WHERE id = ?1",
            [turn_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?;
    let Some((origin, seq, body)) = saved else {
        return Ok(None);
    };
    let mut turn: TurnBody = serde_json::from_str(&body)?;
    turn.steering.push(message.clone());
    let record = Record {
        id: turn_id.to_owned(),
        origin,
        seq: seq as u64,
        kind: RecordKind::Turn,
        body: serde_json::to_value(turn)?,
    };
    tx.execute(
        "UPDATE records SET body = ?2 WHERE id = ?1",
        params![turn_id, body_text(&record)?],
    )
    .context("adding a message to a saved turn")?;
    Ok(Some(record))
}

pub(super) fn insert_in(tx: &Transaction<'_>, record: &Record) -> Result<()> {
    let body_text = body_text(record)?;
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
        RecordBody::Schedule(s) => project_schedule(tx, &s)?,
        RecordBody::Run(e) => project_run(tx, record, &e)?,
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

pub(super) fn append_run(
    tx: &Transaction<'_>,
    origin: &str,
    occurrence: &Occurrence,
    version: &str,
    state: RunState,
    now: i64,
) -> Result<Record> {
    let event = RunEvent {
        id: new_id(),
        run: Run {
            occurrence: occurrence.clone(),
            version: version.into(),
            host: origin.into(),
            state,
            at_ms: now,
        },
    };
    append_in(
        tx,
        origin,
        RecordKind::Run,
        &event.id,
        serde_json::to_value(&event)?,
    )
}

/// Terminal reports refer to a local dispatch. An observer's newer pause or another host's
/// completion must not discard evidence of what this host already sent to its runtime.
pub(super) fn finish_in(
    tx: &Transaction<'_>,
    origin: &str,
    occurrence: &Occurrence,
    version: &str,
    state: RunState,
    now: i64,
) -> Result<Option<Record>> {
    let open: bool = tx.query_row(
        &SCHEDULE_QUERIES.attempt_open,
        params![serde_json::to_string(occurrence)?, version, origin, STARTED],
        |row| row.get(0),
    )?;
    if !open {
        return Ok(None);
    }
    Ok(Some(append_run(
        tx, origin, occurrence, version, state, now,
    )?))
}
