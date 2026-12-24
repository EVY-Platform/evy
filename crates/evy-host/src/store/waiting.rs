//! The rows of the messages that wait for a turn (`waiting_prompts`), so that a restart keeps them.
//! Local only: they are no records, and sync sends nothing else.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};

use super::{Store, settle_waiting_in};
use crate::api::WaitingPrompt;

fn insert_in(conn: &Connection, prompt: &WaitingPrompt) -> Result<()> {
    conn.execute(
        "INSERT INTO waiting_prompts(id, conversation_id, text) VALUES (?1, ?2, ?3)",
        params![prompt.message_id, prompt.conversation_id, prompt.text],
    )
    .context("saving a waiting message")?;
    Ok(())
}

impl Store {
    /// Saves `prompt` as the last waiting message.
    pub(crate) fn add_waiting(&self, prompt: &WaitingPrompt) -> Result<()> {
        insert_in(&self.lock(), prompt)
    }

    /// The waiting message `message_id` is part of the turn `turn_id` from now on.
    pub(crate) fn hand_waiting(&self, message_id: &str, turn_id: &str) -> Result<()> {
        let handed = self
            .lock()
            .execute(
                "UPDATE waiting_prompts SET turn_id = ?2 WHERE id = ?1 AND turn_id IS NULL",
                params![message_id, turn_id],
            )
            .context("handing a waiting message to a turn")?;
        ensure!(handed == 1, "message {message_id} is not saved as waiting");
        Ok(())
    }

    pub(crate) fn remove_waiting(&self, message_id: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM waiting_prompts WHERE id = ?1", [message_id])
            .context("removing a waiting message")?;
        Ok(())
    }

    /// The turn `turn_id` ended, and I was told how: its messages do not run again.
    /// [`Store::commit_turn`] does the same for a turn it saves.
    pub(crate) fn settle_waiting(&self, turn_id: &str) -> Result<()> {
        settle_waiting_in(&self.lock(), turn_id)
    }

    /// Every saved message, all waiting again, the next one to run first. For the start of the
    /// host, when no turn runs: a message that still has a turn was in one that the last run neither
    /// saved nor ended, so it goes to the front.
    pub(crate) fn restore_waiting(&self) -> Result<Vec<WaitingPrompt>> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prompts = tx
            .prepare(
                "SELECT id, conversation_id, text, turn_id IS NOT NULL AS handed
                 FROM waiting_prompts ORDER BY handed DESC, position",
            )?
            .query_map([], |row| {
                let prompt = WaitingPrompt {
                    message_id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    text: row.get(2)?,
                };
                Ok((prompt, row.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<(_, bool)>>>()?;
        let handed = prompts.first().is_some_and(|(_, handed)| *handed);
        let prompts: Vec<_> = prompts.into_iter().map(|(prompt, _)| prompt).collect();
        if handed {
            // Written again in this order, which the next start then finds too.
            tx.execute("DELETE FROM waiting_prompts", [])?;
            for prompt in &prompts {
                insert_in(&tx, prompt)?;
            }
            tx.commit().context("committing")?;
        }
        Ok(prompts)
    }
}

#[cfg(test)]
mod tests {
    use evy_contracts::record::TurnBody;
    use evy_contracts::runtime_names::RuntimeKind;
    use tokio::sync::broadcast::error::TryRecvError;

    use super::*;
    use crate::config::Settings;

    fn open(dir: &tempfile::TempDir) -> Store {
        let settings = Settings::defaults();
        Store::open(&dir.path().join("evy.db"), &settings.engine().store).unwrap()
    }

    fn add(store: &Store, ids: &[&str]) {
        for id in ids {
            let prompt = WaitingPrompt {
                message_id: (*id).to_owned(),
                conversation_id: "chat".to_owned(),
                text: format!("text of {id}"),
            };
            store.add_waiting(&prompt).unwrap();
        }
    }

    fn restored(store: &Store) -> Vec<String> {
        let prompts = store.restore_waiting().unwrap();
        prompts.into_iter().map(|p| p.message_id).collect()
    }

    /// `c` steered the turn of `a` past `b`. The order they return in outlives another restart.
    #[test]
    fn messages_of_a_turn_that_never_ended_return_to_the_front() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        add(&store, &["a", "b", "c", "d"]);
        store.hand_waiting("a", "turn").unwrap();
        store.hand_waiting("c", "turn").unwrap();
        assert!(store.hand_waiting("a", "other").is_err(), "handed twice");
        drop(store);
        for _ in 0..2 {
            assert_eq!(restored(&open(&dir)), ["a", "c", "b", "d"]);
        }
        let store = open(&dir);
        store.hand_waiting("c", "next").unwrap();
        store.remove_waiting("a").unwrap();
        assert_eq!(restored(&store), ["c", "b", "d"]);
    }

    /// The host can die right after the save: nothing else has to happen for the messages of that
    /// turn to be gone.
    #[test]
    fn saving_a_turn_removes_its_messages_in_the_same_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        add(&store, &["own", "steered", "other"]);
        for (message, turn) in [("own", "t1"), ("steered", "t1"), ("other", "t2")] {
            store.hand_waiting(message, turn).unwrap();
        }
        let turn = TurnBody {
            id: "t1".to_owned(),
            conversation_id: "chat".to_owned(),
            parent_turn_id: None,
            runtime: RuntimeKind::Pi,
            model: "model".to_owned(),
            user_text: "text of own".to_owned(),
            assistant_text: "reply".to_owned(),
            started_at_ms: 1,
            completed_at_ms: 2,
            tool_activity: Vec::new(),
            steering: Vec::new(),
            scheduled: None,
        };
        (store.commit_turn("host", None, &turn, &[], "session", None)).unwrap();
        assert_eq!(restored(&store), ["other"]);
    }

    /// Sync sends what the feed announces and what `records` holds.
    #[test]
    fn waiting_messages_never_reach_what_sync_sends() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut feed = store.subscribe();
        add(&store, &["a", "b"]);
        store.hand_waiting("a", "turn").unwrap();
        assert_eq!(restored(&store), ["a", "b"]);
        assert!(matches!(feed.try_recv(), Err(TryRecvError::Empty)));
        assert!(store.cursors().unwrap().is_empty());
        assert_eq!(store.counts().unwrap().records, 0);
    }
}
