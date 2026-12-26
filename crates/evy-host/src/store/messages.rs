//! The rows of what EVY says and asks in a conversation (`evy_messages`).
//!
//! They are no records and stay on this computer. `RecordKind` is a closed list: another computer
//! cannot parse a frame with a kind it does not know, and ends the session. So nothing here writes to
//! `records` or tells the commit feed, which is all that sync sends.

use anyhow::{Context as _, Result};
use evy_contracts::messages::{EvyMessage, MessageKind};
use rusqlite::{OptionalExtension as _, params};

use super::Store;
use super::message_rows::{COLUMNS, message_row, messages_in};

impl Store {
    /// Writes `message`, over the row with its id if there is one.
    pub fn save_message(&self, message: &EvyMessage) -> Result<()> {
        let buttons = serde_json::to_string(&message.buttons)?;
        self.lock()
            .execute(
                "INSERT INTO evy_messages(id, conversation_id, created_at_ms, kind, subject,
                                          revision, text, progress, buttons, details, open)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    revision = excluded.revision, text = excluded.text,
                    progress = excluded.progress, buttons = excluded.buttons,
                    details = excluded.details, open = excluded.open",
                params![
                    message.id,
                    message.conversation_id,
                    message.created_at_ms,
                    message.kind.as_str(),
                    message.subject,
                    message.revision as i64,
                    message.text,
                    message.progress,
                    buttons,
                    message.details,
                    message.open
                ],
            )
            .context("saving a message of EVY")?;
        Ok(())
    }

    /// The latest message of `kind` about `subject`, open or not.
    pub fn message(&self, kind: MessageKind, subject: &str) -> Result<Option<EvyMessage>> {
        let conn = self.lock();
        let mut query = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM evy_messages WHERE kind = ?1 AND subject = ?2
             ORDER BY created_at_ms DESC, id DESC LIMIT 1"
        ))?;
        let found = query.query_row([kind.as_str(), subject], message_row);
        found.optional().context("reading a message of EVY")
    }

    /// The open messages of every conversation, oldest first.
    pub fn open_messages(&self) -> Result<Vec<EvyMessage>> {
        let conn = self.lock();
        let mut query = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM evy_messages WHERE open = 1 ORDER BY created_at_ms, id"
        ))?;
        let rows = query.query_map([], message_row)?;
        (rows.collect::<rusqlite::Result<_>>()).context("reading the open messages of EVY")
    }

    /// The messages of `conversation_id`, oldest first.
    pub fn messages_of(&self, conversation_id: &str) -> Result<Vec<EvyMessage>> {
        messages_in(&self.lock(), conversation_id)
    }
}
