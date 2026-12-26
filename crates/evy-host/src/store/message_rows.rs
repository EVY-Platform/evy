//! Reads the rows of `evy_messages`, also for a query of the chats that has more to read.

use anyhow::{Result, anyhow};
use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use rusqlite::{Connection, Row};

use super::columns::{stored, unreadable};
use crate::api::ConversationSummary;

pub(super) const COLUMNS: &str = "id, conversation_id, created_at_ms, kind, subject, revision, text, progress, \
                       buttons, details, open";

pub(super) fn message_row(row: &Row<'_>) -> rusqlite::Result<EvyMessage> {
    let kind: String = row.get("kind")?;
    let known = (MessageKind::ALL.into_iter()).find(|known| known.as_str() == kind);
    Ok(EvyMessage {
        id: row.get("id")?,
        conversation_id: row.get("conversation_id")?,
        created_at_ms: row.get("created_at_ms")?,
        kind: known.ok_or_else(|| unreadable(anyhow!("unknown message kind {kind:?}")))?,
        subject: row.get("subject")?,
        revision: row.get::<_, i64>("revision")? as u64,
        text: row.get("text")?,
        progress: row.get("progress")?,
        buttons: stored(&row.get::<_, String>("buttons")?)?,
        details: row.get("details")?,
        open: row.get("open")?,
    })
}

/// The messages of `conversation_id`, oldest first.
pub(super) fn messages_in(conn: &Connection, conversation_id: &str) -> Result<Vec<EvyMessage>> {
    let mut query = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM evy_messages WHERE conversation_id = ?1 ORDER BY created_at_ms, id"
    ))?;
    let rows = query.query_map([conversation_id], message_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The conversations that have messages of EVY and are not saved themselves.
pub(super) fn message_only_in(conn: &Connection) -> Result<Vec<ConversationSummary>> {
    let mut query = conn.prepare_cached(
        "SELECT conversation_id, MAX(created_at_ms) FROM evy_messages
         WHERE conversation_id NOT IN (SELECT id FROM conversations) GROUP BY conversation_id",
    )?;
    let rows = query.query_map([], |row| {
        Ok(ConversationSummary {
            id: row.get(0)?,
            title: REPAIR_TEXT.messages.conversation.clone(),
            updated_at_ms: row.get(1)?,
            turn_count: 0,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
