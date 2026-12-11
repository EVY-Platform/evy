//! Immutable schedule revisions and occurrence events share the normal replicated log.
//! SQL projects them in deterministic order, including histories received after a partition.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::de::DeserializeOwned;

use super::{Store, append_conversation_if_absent, append_in};
use crate::record::{ConversationBody, Record, RecordKind, new_id};
use crate::schedule::{Occurrence, Recurrence, Run, RunEvent, RunState, Schedule, ScheduleStatus};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY, version TEXT NOT NULL, revision INTEGER NOT NULL,
    removed INTEGER NOT NULL, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS schedule_runs (
    occurrence TEXT PRIMARY KEY, rank INTEGER NOT NULL, event_id TEXT NOT NULL, body TEXT NOT NULL,
    turn_id TEXT);
CREATE INDEX IF NOT EXISTS requested_schedule_runs ON schedule_runs(occurrence) WHERE rank=0;
CREATE TABLE IF NOT EXISTS schedule_attempts (
    occurrence TEXT NOT NULL, version TEXT NOT NULL, host TEXT NOT NULL, rank INTEGER NOT NULL,
    PRIMARY KEY (occurrence,version,host));
CREATE TABLE IF NOT EXISTS schedule_results (
    turn_id TEXT PRIMARY KEY, occurrence TEXT NOT NULL);
CREATE VIEW IF NOT EXISTS visible_turns AS
    SELECT t.* FROM turns t WHERE NOT EXISTS (
        SELECT 1 FROM schedule_results sr JOIN schedule_runs r ON r.occurrence=sr.occurrence
        WHERE sr.turn_id=t.id AND r.turn_id IS NOT sr.turn_id);
";

pub(super) fn project_schedule(tx: &Transaction<'_>, schedule: &Schedule) -> Result<()> {
    ensure!(
        schedule.revision > 0 && schedule.revision <= i64::MAX as u64,
        "invalid schedule revision"
    );
    ensure!(
        !schedule.id.is_empty()
            && !schedule.version.is_empty()
            && !schedule.conversation_id.is_empty(),
        "missing schedule identity"
    );
    ensure!(
        !schedule.prompt.trim().is_empty(),
        "schedule prompt is empty"
    );
    schedule.recurrence.validate()?;
    tx.execute(
        "INSERT INTO schedules (id,version,revision,removed,body) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(id) DO UPDATE SET version=excluded.version, revision=excluded.revision,
            removed=excluded.removed, body=excluded.body
         WHERE (excluded.removed,excluded.revision,excluded.version) >
               (schedules.removed,schedules.revision,schedules.version)",
        params![
            schedule.id,
            schedule.version,
            schedule.revision as i64,
            schedule.status == ScheduleStatus::Removed,
            serde_json::to_string(schedule)?
        ],
    )?;
    Ok(())
}

// The strongest evidence wins. A reported completion is authoritative even when a different
// partition marked a dispatch interrupted or skipped. Ties use an immutable event ID.
fn rank(state: &RunState) -> u8 {
    match state {
        RunState::Requested => 0,
        RunState::Skipped => 1,
        RunState::Started => 2,
        RunState::Interrupted => 3,
        RunState::Failed { .. } | RunState::FailedBeforeDispatch { .. } => 4,
        RunState::Completed { .. } => 5,
    }
}

pub(super) fn project_run(tx: &Transaction<'_>, record: &Record, event: &RunEvent) -> Result<()> {
    let run = &event.run;
    ensure!(
        record.origin == run.host
            && !run.version.is_empty()
            && !run.occurrence.schedule_id.is_empty(),
        "invalid scheduled run identity"
    );
    let occurrence = serde_json::to_string(&run.occurrence)?;
    let rank = rank(&run.state);
    let turn_id = if let RunState::Completed { turn_id } = &run.state {
        tx.execute(
            "INSERT INTO schedule_results (turn_id,occurrence) VALUES (?1,?2)",
            params![turn_id, occurrence],
        )?;
        Some(turn_id)
    } else {
        None
    };
    if rank >= 2 {
        tx.execute(
            "INSERT INTO schedule_attempts (occurrence,version,host,rank) VALUES (?1,?2,?3,?4)
             ON CONFLICT(occurrence,version,host) DO UPDATE SET rank=MAX(rank,excluded.rank)",
            params![occurrence, run.version, run.host, rank],
        )?;
    }
    tx.execute(
        "INSERT INTO schedule_runs (occurrence,rank,event_id,body,turn_id) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(occurrence) DO UPDATE SET rank=excluded.rank,event_id=excluded.event_id,
            body=excluded.body,turn_id=excluded.turn_id
         WHERE (excluded.rank,excluded.event_id) > (schedule_runs.rank,schedule_runs.event_id)",
        params![
            occurrence,
            rank,
            event.id,
            serde_json::to_string(run)?,
            turn_id
        ],
    )?;
    Ok(())
}

fn get_body<T: DeserializeOwned>(conn: &Connection, sql: &str, id: &str) -> Result<Option<T>> {
    let body: Option<String> = conn.query_row(sql, [id], |row| row.get(0)).optional()?;
    Ok(body.map(|json| serde_json::from_str(&json)).transpose()?)
}

fn bodies<T: DeserializeOwned>(conn: &Connection, sql: &str) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

fn schedule_in(conn: &Connection, id: &str) -> Result<Option<Schedule>> {
    get_body(conn, "SELECT body FROM schedules WHERE id=?1", id)
}

fn run_in(conn: &Connection, occurrence: &Occurrence) -> Result<Option<Run>> {
    get_body(
        conn,
        "SELECT body FROM schedule_runs WHERE occurrence=?1",
        &serde_json::to_string(occurrence)?,
    )
}

fn append_schedule(tx: &Transaction<'_>, origin: &str, schedule: &Schedule) -> Result<Record> {
    append_in(
        tx,
        origin,
        RecordKind::Schedule,
        &schedule.version,
        serde_json::to_value(schedule)?,
    )
}

fn save_revision(
    tx: &Transaction<'_>,
    origin: &str,
    mut schedule: Schedule,
    now: i64,
) -> Result<(Schedule, Vec<Record>)> {
    schedule.version = new_id();
    schedule.revision += 1;
    schedule.effective_ms = now;
    let record = append_schedule(tx, origin, &schedule)?;
    Ok((schedule, vec![record]))
}

fn append_run(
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

fn eligible(
    tx: &Transaction<'_>,
    occurrence: &Occurrence,
    version: &str,
    now: i64,
) -> Result<bool> {
    let Some(schedule) = schedule_in(tx, &occurrence.schedule_id)? else {
        return Ok(false);
    };
    if schedule.version != version
        || schedule.status != ScheduleStatus::Active
        || occurrence.due_ms > now
    {
        return Ok(false);
    }
    if let Some(manual_id) = &occurrence.manual_id {
        return Ok(!manual_id.is_empty());
    }
    Ok(occurrence.due_ms >= schedule.effective_ms
        && schedule
            .recurrence
            .next_after(occurrence.due_ms.saturating_sub(1))?
            == Some(occurrence.due_ms))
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
    let open: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM schedule_attempts WHERE occurrence=?1 AND version=?2 AND host=?3 AND rank=?4)",
        params![serde_json::to_string(occurrence)?,version,origin,rank(&RunState::Started)], |row| row.get(0))?;
    if !open {
        return Ok(None);
    }
    Ok(Some(append_run(
        tx, origin, occurrence, version, state, now,
    )?))
}

impl Store {
    pub fn schedule(&self, id: &str) -> Result<Option<Schedule>> {
        schedule_in(&self.lock(), id)
    }

    /// Includes removal tombstones so callers can distinguish removal from an unknown ID.
    pub fn schedules(&self) -> Result<Vec<Schedule>> {
        bodies(&self.lock(), "SELECT body FROM schedules ORDER BY id")
    }

    pub fn runs(&self) -> Result<Vec<Run>> {
        bodies(
            &self.lock(),
            "SELECT body FROM schedule_runs ORDER BY occurrence",
        )
    }

    /// Approved missed and manual occurrences that still need dispatch.
    pub fn requested_runs(&self) -> Result<Vec<Run>> {
        bodies(
            &self.lock(),
            "SELECT r.body FROM schedule_runs r JOIN schedules s
             ON s.id=json_extract(r.body,'$.occurrence.schedule_id')
                AND s.version=json_extract(r.body,'$.version')
             WHERE r.rank=0 AND json_extract(s.body,'$.status')='active'
             ORDER BY r.occurrence",
        )
    }

    /// Includes this host's unsettled attempts even if a partition already reported a stronger
    /// result for the same occurrence. On restart these attempts require an Interrupted event.
    pub fn open_attempts(&self, origin: &str) -> Result<Vec<(Occurrence, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT occurrence,version FROM schedule_attempts WHERE host=?1 AND rank=?2",
        )?;
        let rows = stmt.query_map(params![origin, rank(&RunState::Started)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (occurrence, version) = row?;
            Ok((serde_json::from_str(&occurrence)?, version))
        })
        .collect()
    }

    pub fn run(&self, occurrence: &Occurrence) -> Result<Option<Run>> {
        run_in(&self.lock(), occurrence)
    }

    pub fn create_schedule(
        &self,
        origin: &str,
        conversation: &ConversationBody,
        recurrence: Recurrence,
        prompt: &str,
        now: i64,
    ) -> Result<Schedule> {
        let schedule = Schedule {
            id: new_id(),
            version: new_id(),
            revision: 1,
            status: ScheduleStatus::Active,
            recurrence,
            prompt: prompt.to_owned(),
            conversation_id: conversation.id.clone(),
            effective_ms: now,
        };
        let ((), _) = self.write(|tx| {
            let mut records = Vec::new();
            records.extend(append_conversation_if_absent(tx, origin, conversation)?);
            records.push(append_schedule(tx, origin, &schedule)?);
            Ok(((), records))
        })?;
        Ok(schedule)
    }

    pub fn update_schedule(
        &self,
        origin: &str,
        id: &str,
        recurrence: Recurrence,
        prompt: &str,
        now: i64,
    ) -> Result<Schedule> {
        let (schedule, _) = self.write(|tx| {
            let mut schedule = schedule_in(tx, id)?.context("schedule does not exist")?;
            ensure!(
                schedule.status != ScheduleStatus::Removed,
                "schedule was removed"
            );
            if schedule.recurrence == recurrence && schedule.prompt == prompt {
                return Ok((schedule, vec![]));
            }
            schedule.recurrence = recurrence;
            schedule.prompt = prompt.to_owned();
            save_revision(tx, origin, schedule, now)
        })?;
        Ok(schedule)
    }

    pub fn set_schedule_status(
        &self,
        origin: &str,
        id: &str,
        status: ScheduleStatus,
        now: i64,
    ) -> Result<Schedule> {
        let (schedule, _) = self.write(|tx| {
            let mut schedule = schedule_in(tx, id)?.context("schedule does not exist")?;
            if status == schedule.status {
                return Ok((schedule, vec![]));
            }
            ensure!(
                schedule.status != ScheduleStatus::Removed,
                "schedule was removed"
            );
            schedule.status = status;
            save_revision(tx, origin, schedule, now)
        })?;
        Ok(schedule)
    }

    /// Atomically fence a dispatch immediately before ACP. Refused and duplicate transitions
    /// return false. A Completed outcome can only be appended together with its chat turn.
    pub fn transition_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        state: RunState,
        now: i64,
    ) -> Result<bool> {
        let (added, _) = self.write(|tx| {
            let record = match state {
                RunState::Completed { .. } => {
                    anyhow::bail!("use commit_scheduled_turn to finish a scheduled turn")
                }
                RunState::Failed { .. } | RunState::Interrupted => {
                    finish_in(tx, origin, occurrence, version, state, now)?
                }
                RunState::Requested
                | RunState::Skipped
                | RunState::Started
                | RunState::FailedBeforeDispatch { .. } => {
                    if !eligible(tx, occurrence, version, now)? {
                        return Ok((false, vec![]));
                    }
                    let previous = run_in(tx, occurrence)?;
                    let admissible = match (&state, &previous) {
                        (
                            RunState::Started
                            | RunState::Skipped
                            | RunState::FailedBeforeDispatch { .. },
                            Some(run),
                        ) => run.state == RunState::Requested && run.version == version,
                        (RunState::Started, None) => occurrence.manual_id.is_none(),
                        (_, None) => true,
                        _ => false,
                    };
                    if !admissible {
                        return Ok((false, vec![]));
                    }
                    Some(append_run(tx, origin, occurrence, version, state, now)?)
                }
            };
            Ok((record.is_some(), record.into_iter().collect()))
        })?;
        Ok(added)
    }

    /// All missed occurrences in one user decision pass the current-revision check together.
    pub fn decide_missed(
        &self,
        origin: &str,
        decisions: &[(Occurrence, String)],
        run: bool,
        now: i64,
    ) -> Result<bool> {
        let (added, _) = self.write(|tx| {
            let state = if run {
                RunState::Requested
            } else {
                RunState::Skipped
            };
            let mut pending = std::collections::BTreeSet::new();
            for (occurrence, version) in decisions {
                if occurrence.manual_id.is_some() || !eligible(tx, occurrence, version, now)? {
                    return Ok((false, vec![]));
                }
                match run_in(tx, occurrence)? {
                    None => {
                        pending.insert((occurrence, version));
                    }
                    Some(previous) if previous.version == *version && previous.state == state => {}
                    Some(_) => return Ok((false, vec![])),
                }
            }
            let records = pending
                .into_iter()
                .map(|(occurrence, version)| {
                    append_run(tx, origin, occurrence, version, state.clone(), now)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((!records.is_empty(), records))
        })?;
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::TurnBody;
    use crate::runtime::RuntimeKind;
    use crate::schedule::Frequency;
    use crate::store::InsertOutcome;

    fn create(store: &Store) -> Schedule {
        let conversation = ConversationBody {
            id: "chat".into(),
            title: "Quiz".into(),
            created_at_ms: 0,
        };
        let recurrence = Recurrence {
            frequency: Frequency::Hourly,
            start_local: "1970-01-01T00:00".into(),
            timezone: "UTC".into(),
        };
        store
            .create_schedule("a", &conversation, recurrence, "Give me a quiz", 0)
            .unwrap()
    }

    fn occurrence(schedule: &Schedule, due_ms: i64) -> Occurrence {
        Occurrence {
            schedule_id: schedule.id.clone(),
            due_ms,
            manual_id: None,
        }
    }

    fn peer_copy(from: &Store, to: &Store, origin: &str) {
        for r in from.records_after(origin, 0, 100).unwrap() {
            assert!(matches!(
                to.insert_remote(&r).unwrap(),
                InsertOutcome::Inserted | InsertOutcome::Duplicate
            ));
        }
    }

    #[test]
    fn multiple_missed_decisions_are_atomic_and_do_not_replay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let s = create(&store);
        let early = occurrence(&s, 0);
        let late = occurrence(&s, 3_600_000);
        let batch = vec![
            (early.clone(), s.version.clone()),
            (late.clone(), s.version.clone()),
        ];
        assert!(!store.decide_missed("a", &batch, true, 1).unwrap());
        assert!(store.runs().unwrap().is_empty());
        assert!(store.decide_missed("a", &batch, true, 3_600_000).unwrap());
        assert!(!store.decide_missed("a", &batch, true, 3_600_000).unwrap());
        assert!(!store.decide_missed("a", &batch, false, 3_600_000).unwrap());
        let paused = store
            .set_schedule_status("a", &s.id, ScheduleStatus::Paused, 3_600_001)
            .unwrap();
        assert_eq!(paused.revision, 2);
        assert!(
            !store
                .transition_run("a", &late, &s.version, RunState::Started, 3_600_002)
                .unwrap()
        );
        let resumed = store
            .set_schedule_status("a", &s.id, ScheduleStatus::Active, 7_200_000)
            .unwrap();
        assert!(
            !store
                .transition_run("a", &late, &resumed.version, RunState::Started, 7_200_001)
                .unwrap()
        );
        assert!(
            store
                .transition_run(
                    "a",
                    &occurrence(&s, 7_200_000),
                    &resumed.version,
                    RunState::Started,
                    7_200_001
                )
                .unwrap()
        );
    }

    #[test]
    fn only_dispatching_host_can_finish_and_restart_never_redispatches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = Store::open(&path).unwrap();
        let s = create(&store);
        assert!(store.conversation("chat").unwrap().is_some());
        let due = occurrence(&s, 0);
        assert!(
            store
                .transition_run("a", &due, &s.version, RunState::Started, 1)
                .unwrap()
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(
            !store
                .transition_run("a", &due, &s.version, RunState::Started, 2)
                .unwrap()
        );
        assert!(
            !store
                .transition_run("b", &due, &s.version, RunState::Interrupted, 2)
                .unwrap()
        );
        store
            .set_schedule_status("a", &s.id, ScheduleStatus::Removed, 3)
            .unwrap();
        assert!(
            store
                .transition_run("a", &due, &s.version, RunState::Interrupted, 4)
                .unwrap()
        );
        assert!(
            !store
                .transition_run("a", &due, &s.version, RunState::Interrupted, 5)
                .unwrap()
        );
    }

    fn finish(store: &Store, origin: &str, s: &Schedule, due: &Occurrence) {
        let turn = TurnBody {
            id: format!("turn-{origin}"),
            conversation_id: "chat".into(),
            parent_turn_id: None,
            runtime: RuntimeKind::Pi,
            model: "model".into(),
            user_text: "quiz".into(),
            assistant_text: origin.into(),
            tool_activity: vec![],
            scheduled: Some(due.clone()),
            started_at_ms: 1,
            completed_at_ms: 2,
        };
        store
            .commit_scheduled_turn(origin, None, &turn, &[], "session", &s.version)
            .unwrap();
    }

    #[test]
    fn edits_keep_the_destination_and_paused_state_and_fail_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let s = create(&store);
        let paused = store
            .set_schedule_status("a", &s.id, ScheduleStatus::Paused, 1)
            .unwrap();
        let mut recurrence = s.recurrence.clone();
        recurrence.frequency = Frequency::Weekly;
        let edited = store
            .update_schedule("a", &s.id, recurrence.clone(), "Changed quiz", 2)
            .unwrap();
        assert_eq!(edited.revision, paused.revision + 1);
        assert_ne!(edited.version, paused.version);
        assert_eq!(edited.conversation_id, s.conversation_id);
        assert_eq!(edited.status, ScheduleStatus::Paused);
        assert_eq!(
            store
                .update_schedule("a", &s.id, recurrence.clone(), "Changed quiz", 3)
                .unwrap(),
            edited
        );
        assert!(
            store
                .update_schedule("a", &s.id, recurrence.clone(), "  ", 4)
                .is_err()
        );
        assert_eq!(store.schedule(&s.id).unwrap(), Some(edited));
        store
            .set_schedule_status("a", &s.id, ScheduleStatus::Removed, 5)
            .unwrap();
        assert!(
            store
                .update_schedule("a", &s.id, recurrence, "Removed quiz", 6)
                .is_err()
        );
    }

    #[test]
    fn manual_requests_are_independent_and_require_an_explicit_request() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let s = create(&store);
        let mut manual = occurrence(&s, 0);
        manual.manual_id = Some("manual-request".into());
        assert!(
            !store
                .transition_run("a", &manual, &s.version, RunState::Started, 0)
                .unwrap()
        );
        assert!(
            store
                .transition_run("a", &manual, &s.version, RunState::Requested, 0)
                .unwrap()
        );
        assert_eq!(store.requested_runs().unwrap().len(), 1);
        assert!(
            store
                .transition_run("b", &manual, &s.version, RunState::Started, 0)
                .unwrap()
        );
        assert!(store.requested_runs().unwrap().is_empty());
        assert!(
            store
                .transition_run("a", &occurrence(&s, 0), &s.version, RunState::Started, 0)
                .unwrap()
        );
        assert_eq!(store.open_attempts("b").unwrap(), vec![(manual, s.version)]);
    }

    #[test]
    fn partitions_merge_both_attempts_but_only_one_chat_result() {
        let dir = tempfile::tempdir().unwrap();
        let a = Store::open(&dir.path().join("a")).unwrap();
        let b = Store::open(&dir.path().join("b")).unwrap();
        let s = create(&a);
        let due = occurrence(&s, 0);
        peer_copy(&a, &b, "a");
        for (store, origin) in [(&a, "a"), (&b, "b")] {
            assert!(
                store
                    .transition_run(origin, &due, &s.version, RunState::Started, 1)
                    .unwrap()
            );
            finish(store, origin, &s, &due);
        }
        a.set_schedule_status("a", &s.id, ScheduleStatus::Paused, 2)
            .unwrap();
        a.set_schedule_status("a", &s.id, ScheduleStatus::Active, 3)
            .unwrap();
        b.set_schedule_status("b", &s.id, ScheduleStatus::Removed, 2)
            .unwrap();
        peer_copy(&a, &b, "a");
        peer_copy(&b, &a, "b");
        assert_eq!(a.schedule(&s.id).unwrap(), b.schedule(&s.id).unwrap());
        assert_eq!(
            a.schedule(&s.id).unwrap().unwrap().status,
            ScheduleStatus::Removed
        );
        assert_eq!(a.run(&due).unwrap(), b.run(&due).unwrap());
        assert_eq!(a.turn_ids("chat").unwrap(), b.turn_ids("chat").unwrap());
        assert_eq!(a.conversation("chat").unwrap().unwrap().turn_count, 1);
        assert_eq!(a.turns("chat").unwrap().len(), 1);
        assert_eq!(a.counts().unwrap().turns, 2); // both audit records survive
    }
}
