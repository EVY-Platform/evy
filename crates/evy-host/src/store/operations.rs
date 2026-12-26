//! What each task that has not ended asked to do (`task_operations`). It ties an operation of the
//! permission store to its task, so that a task that carries on or starts again knows what it did.
//! Local only. The rows go with the task ([`Store::settle_waiting`], [`Store::commit_turn`]).

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde_json::Value;

use super::{Store, stored};

/// A step as it is saved, before the permission store records it as dispatched.
pub(crate) struct Link<'a> {
    pub operation: &'a str,
    pub turn_id: &'a str,
    pub tool: &'a str,
    /// Of the tool and its arguments: the same step asked for again has the same one.
    pub digest: &'a str,
    /// What I am shown of the step.
    pub step: &'a str,
    /// It changes nothing.
    pub reads: bool,
}

/// A step as it was saved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TaskStep {
    pub operation: String,
    /// Its place in the task, from 1.
    pub position: i64,
    pub digest: String,
    pub step: String,
    pub reads: bool,
    /// The permission store cannot say what became of it.
    pub unsure: bool,
    /// What I chose, when it may have happened.
    pub answer: Option<String>,
    /// What one of EVY's own tools answered: it is done.
    pub result: Option<Value>,
}

/// Saves `link` as the last step of its task, with its `result` when it is one of EVY's own tools.
pub(super) fn link_in(conn: &Connection, link: &Link<'_>, result: Option<&str>) -> Result<()> {
    conn.execute(
        "INSERT INTO task_operations(operation, turn_id, position, tool, digest, step, reads, result)
         SELECT ?1, ?2, COALESCE(MAX(position), 0) + 1, ?3, ?4, ?5, ?6, ?7
         FROM task_operations WHERE turn_id = ?2",
        params![
            link.operation,
            link.turn_id,
            link.tool,
            link.digest,
            link.step,
            link.reads,
            result
        ],
    )
    .context("saving a step of the task")?;
    Ok(())
}

impl Store {
    /// The steps of the task `turn_id`, in order.
    pub(crate) fn task_steps(&self, turn_id: &str) -> Result<Vec<TaskStep>> {
        let conn = self.lock();
        let mut query = conn.prepare_cached(
            "SELECT operation, position, digest, step, reads, unsure, answer, result
             FROM task_operations WHERE turn_id = ?1 ORDER BY position",
        )?;
        let rows = query.query_map([turn_id], |row| {
            let step = TaskStep {
                operation: row.get(0)?,
                position: row.get(1)?,
                digest: row.get(2)?,
                step: row.get(3)?,
                reads: row.get(4)?,
                unsure: row.get(5)?,
                answer: row.get(6)?,
                result: None,
            };
            Ok((step, row.get::<_, Option<String>>(7)?))
        })?;
        let steps = rows.map(|row| {
            let (step, result) = row?;
            let result = result.as_deref().map(stored).transpose()?;
            Ok(TaskStep { result, ..step })
        });
        (steps.collect::<Result<_>>()).context("reading the steps of a task")
    }

    /// Saves what I chose for the step `operation`.
    pub(crate) fn answer_operation(&self, operation: &str, answer: &str) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE task_operations SET answer = ?2 WHERE operation = ?1",
                [operation, answer],
            )
            .context("saving an answer about a step")?;
        Ok(())
    }

    /// Saves `link` as the last step of its task.
    pub(crate) fn link_operation(&self, link: &Link<'_>) -> Result<()> {
        link_in(&self.lock(), link, None)
    }

    /// The permission store is created anew, so it says nothing of the steps saved here: each may have
    /// happened. EVY's own tools have their answer here.
    pub(crate) fn doubt_operations(&self) -> Result<()> {
        self.lock()
            .execute(
                "UPDATE task_operations SET unsure = 1 WHERE result IS NULL",
                [],
            )
            .context("marking the steps whose record is gone")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::WaitingPrompt;
    use crate::config::Settings;

    fn open(dir: &tempfile::TempDir) -> Store {
        let settings = Settings::defaults();
        Store::open(&dir.path().join("evy.db"), &settings.engine().store).unwrap()
    }

    fn link(store: &Store, operation: &str, turn_id: &str) {
        let link = Link {
            operation,
            turn_id,
            tool: "bash",
            digest: "digest",
            step: "git push",
            reads: false,
        };
        store.link_operation(&link).unwrap();
    }

    /// Each saved step in order: its id, its place in the task and whether it is unsure.
    fn rows(store: &Store) -> Vec<(String, i64, bool)> {
        let conn = store.lock();
        let mut query = conn
            .prepare("SELECT operation, position, unsure FROM task_operations ORDER BY turn_id, position")
            .unwrap();
        let rows = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn the_steps_of_a_task_keep_their_order_and_go_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        for (operation, turn) in [("a", "t1"), ("b", "t2"), ("c", "t1")] {
            link(&store, operation, turn);
        }
        drop(store);
        let store = open(&dir);
        let row = |id: &str, at| (id.to_owned(), at, false);
        assert_eq!(rows(&store), [row("a", 1), row("c", 2), row("b", 1)]);
        store.settle_waiting("t1").unwrap();
        assert_eq!(rows(&store), [row("b", 1)]);
    }

    #[test]
    fn a_start_keeps_only_the_steps_of_the_tasks_that_start_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mine = WaitingPrompt::new(None, "push it".to_owned());
        store.add_waiting(&mine).unwrap();
        store.hand_waiting(&mine.message_id, "mine").unwrap();
        link(&store, "a", "mine");
        link(&store, "b", "scheduled");
        store.restore_waiting().unwrap();
        assert_eq!(rows(&store), [("a".to_owned(), 1, false)]);
    }

    #[test]
    fn a_step_whose_record_is_gone_is_unsure_until_its_task_ends() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        link(&store, "a", "t1");
        store.doubt_operations().unwrap();
        link(&store, "b", "t1");
        let unsure = [("a".to_owned(), 1, true), ("b".to_owned(), 2, false)];
        assert_eq!(rows(&store), unsure);
    }
}
