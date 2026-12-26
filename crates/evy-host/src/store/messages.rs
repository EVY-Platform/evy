//! The rows of what EVY says and asks in a conversation (`evy_messages`).
//!
//! They are no records and stay on this computer. `RecordKind` is a closed list: another computer
//! cannot parse a frame with a kind it does not know, and ends the session. So nothing here writes to
//! `records` or tells the commit feed, which is all that sync sends.

use anyhow::{Context as _, Result};
use evy_contracts::messages::{EvyMessage, MessageKind};
use rusqlite::{Connection, OptionalExtension as _, params};

use super::Store;
use super::message_rows::{COLUMNS, message_row, messages_in};

impl Store {
    /// Writes `message`, over the row with its id if there is one.
    pub fn save_message(&self, message: &EvyMessage) -> Result<()> {
        save_in(&self.lock(), message)
    }

    /// [`Self::save_message`] with `record`, how far the fix it tells of is.
    pub(crate) fn save_fix(&self, message: &EvyMessage, record: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        save_in(&tx, message)?;
        tx.execute(
            "INSERT INTO evy_fixes(message_id, record) VALUES (?1, ?2)
             ON CONFLICT(message_id) DO UPDATE SET record = excluded.record",
            params![message.id, record],
        )
        .context("saving how far a fix is")?;
        tx.commit().context("committing")
    }

    /// How far the fix is that the message `id` tells of.
    pub(crate) fn fix_record(&self, id: &str) -> Result<String> {
        let read = self.lock().query_row(
            "SELECT record FROM evy_fixes WHERE message_id = ?1",
            [id],
            |row| row.get(0),
        );
        read.with_context(|| format!("reading how far the fix of the message {id} is"))
    }

    /// The latest message of `kind` about `subject` that says `text`, open or not, made at `since_ms`
    /// or later.
    pub(crate) fn message_saying(
        &self,
        kind: MessageKind,
        subject: &str,
        text: &str,
        since_ms: i64,
    ) -> Result<Option<EvyMessage>> {
        let conn = self.lock();
        let mut query = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM evy_messages WHERE kind = ?1 AND subject = ?2
                AND created_at_ms >= ?3 AND text = ?4
             ORDER BY created_at_ms DESC, id DESC LIMIT 1"
        ))?;
        let of = params![kind.as_str(), subject, since_ms, text];
        let found = query.query_row(of, message_row);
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

fn save_in(conn: &Connection, message: &EvyMessage) -> Result<()> {
    let buttons = serde_json::to_string(&message.buttons)?;
    conn.execute(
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

#[cfg(test)]
mod tests {
    use evy_contracts::messages::MessageButton;
    use evy_test_support::faults::{Write, WriteFault};

    use super::*;
    use crate::config::Settings;
    use crate::store::database_failed;

    /// EVY looks for the open message before it writes one. A second would be answered apart.
    #[test]
    fn a_second_open_message_of_a_kind_and_subject_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::defaults();
        let store = Store::open(&dir.path().join("evy.db"), &settings.engine().store).unwrap();
        let first = EvyMessage {
            id: "first".to_owned(),
            revision: 1,
            conversation_id: "chat".to_owned(),
            created_at_ms: 1,
            kind: MessageKind::MissedRun,
            subject: "version".to_owned(),
            text: "Shall I?".to_owned(),
            progress: None,
            buttons: vec![MessageButton::answer("run", "Run it now")],
            details: None,
            open: true,
        };
        let second = EvyMessage {
            id: "second".to_owned(),
            ..first.clone()
        };
        store.save_message(&first).unwrap();
        let refused = store.save_message(&second).unwrap_err();
        assert!(database_failed(&refused), "{refused:#}");
        assert_eq!(store.open_messages().unwrap(), std::slice::from_ref(&first));

        // Once the first is closed, the next question about the same thing is a message of its own.
        let closed = EvyMessage {
            open: false,
            ..first
        };
        store.save_message(&closed).unwrap();
        store.save_message(&second).unwrap();
        assert_eq!(
            store.open_messages().unwrap(),
            std::slice::from_ref(&second)
        );
        assert_eq!(store.messages_of("chat").unwrap(), [closed, second]);
    }

    fn said(text: &str, created_at_ms: i64) -> EvyMessage {
        EvyMessage {
            id: text.to_owned(),
            revision: 1,
            conversation_id: "chat".to_owned(),
            created_at_ms,
            kind: MessageKind::MissedRun,
            subject: "version".to_owned(),
            text: text.to_owned(),
            progress: None,
            buttons: Vec::new(),
            details: None,
            open: false,
        }
    }

    #[test]
    fn a_fix_and_its_message_are_saved_together_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::defaults();
        let store = Store::open(&dir.path().join("evy.db"), &settings.engine().store).unwrap();
        let message = said("EVY is fixing it", 5);
        let fault = WriteFault::on(store.path(), "evy_fixes", &[Write::Insert]);
        store.save_fix(&message, "one").unwrap_err();
        assert_eq!(store.messages_of("chat").unwrap(), []);
        drop(fault);
        store.save_fix(&message, "one").unwrap();
        assert_eq!(
            store.messages_of("chat").unwrap(),
            std::slice::from_ref(&message)
        );
        assert_eq!(store.fix_record(&message.id).unwrap(), "one");
    }

    #[test]
    fn a_message_is_found_by_what_it_says_unless_it_is_older() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::defaults();
        let store = Store::open(&dir.path().join("evy.db"), &settings.engine().store).unwrap();
        let (none_ran, unreached) = (said("none ran it", 5), said("not reached", 6));
        store.save_message(&none_ran).unwrap();
        store.save_message(&unreached).unwrap();
        let find = |subject: &str, since_ms| {
            let kind = MessageKind::MissedRun;
            (store.message_saying(kind, subject, "none ran it", since_ms)).unwrap()
        };
        assert_eq!(find("version", 5), Some(none_ran), "not only the latest");
        assert_eq!(find("version", 6), None, "it was about earlier runs");
        assert_eq!(find("another version", 5), None);
    }
}
