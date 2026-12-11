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

fn bodies<T: DeserializeOwned>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params, |row| row.get::<_, String>(0))?;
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

/// A queued run belongs to the revision it was requested under, so a pause, resume, edit or
/// removal cancels it in the same transaction. A request another host queued that has not
/// arrived yet stays in the log; `requested_runs` ignores it because its version is not current.
fn save_revision(
    tx: &Transaction<'_>,
    origin: &str,
    mut schedule: Schedule,
    now: i64,
) -> Result<(Schedule, Vec<Record>)> {
    let queued: Vec<Run> = bodies(
        tx,
        "SELECT body FROM schedule_runs
         WHERE rank=0 AND json_extract(body,'$.occurrence.schedule_id')=?1",
        [&schedule.id],
    )?;
    let mut records = queued
        .iter()
        .map(|run| {
            append_run(
                tx,
                origin,
                &run.occurrence,
                &run.version,
                RunState::Skipped,
                now,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    schedule.version = new_id();
    schedule.revision += 1;
    schedule.effective_ms = now;
    records.push(append_schedule(tx, origin, &schedule)?);
    Ok((schedule, records))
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

/// Record a state for an occurrence that has not reached a runtime. A queued request can be
/// started, skipped or failed. An occurrence with no run can take any state, except that a manual
/// run must be requested before it starts.
fn open_in(
    tx: &Transaction<'_>,
    origin: &str,
    occurrence: &Occurrence,
    version: &str,
    state: RunState,
    now: i64,
) -> Result<Option<Record>> {
    if !eligible(tx, occurrence, version, now)? {
        return Ok(None);
    }
    let admissible = match run_in(tx, occurrence)? {
        Some(previous) => {
            state != RunState::Requested
                && previous.state == RunState::Requested
                && previous.version == version
        }
        None => state != RunState::Started || occurrence.manual_id.is_none(),
    };
    if !admissible {
        return Ok(None);
    }
    Ok(Some(append_run(
        tx, origin, occurrence, version, state, now,
    )?))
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
        bodies(&self.lock(), "SELECT body FROM schedules ORDER BY id", [])
    }

    pub fn runs(&self) -> Result<Vec<Run>> {
        bodies(
            &self.lock(),
            "SELECT body FROM schedule_runs ORDER BY occurrence",
            [],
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
            [],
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

    /// Queue one run. False when the schedule moved on or the occurrence already has a run.
    pub(crate) fn request_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        now: i64,
    ) -> Result<bool> {
        self.open_run(origin, occurrence, version, RunState::Requested, &[], now)
    }

    /// Atomically fence a dispatch immediately before ACP. False when the schedule moved on or
    /// another host already holds the occurrence.
    pub(crate) fn claim_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        superseded: &[Occurrence],
        now: i64,
    ) -> Result<bool> {
        self.open_run(
            origin,
            occurrence,
            version,
            RunState::Started,
            superseded,
            now,
        )
    }

    /// Close an occurrence that never reached the runtime: failed with `error`, or skipped.
    pub(crate) fn decline_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        superseded: &[Occurrence],
        error: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        let state = match error {
            Some(error) => RunState::FailedBeforeDispatch {
                error: error.to_owned(),
            },
            None => RunState::Skipped,
        };
        self.open_run(origin, occurrence, version, state, superseded, now)
    }

    /// `superseded` are older due occurrences this one stands in for. Those that still have no
    /// run are skipped in the same transaction, so one outcome settles the whole backlog.
    fn open_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        state: RunState,
        superseded: &[Occurrence],
        now: i64,
    ) -> Result<bool> {
        let (opened, _) = self.write(|tx| {
            let Some(record) = open_in(tx, origin, occurrence, version, state, now)? else {
                return Ok((false, vec![]));
            };
            let mut records = vec![record];
            for older in superseded {
                if run_in(tx, older)?.is_none() && eligible(tx, older, version, now)? {
                    let skipped = RunState::Skipped;
                    records.push(append_run(tx, origin, older, version, skipped, now)?);
                }
            }
            Ok((true, records))
        })?;
        Ok(opened)
    }

    /// Close a dispatch this host claimed: failed with `error`, or interrupted when the host
    /// stopped before it learned the outcome. False when this host holds no open claim. A
    /// completion is written by `commit_turn` together with its chat turn.
    pub(crate) fn finish_run(
        &self,
        origin: &str,
        occurrence: &Occurrence,
        version: &str,
        error: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        let state = match error {
            Some(error) => RunState::Failed {
                error: error.to_owned(),
            },
            None => RunState::Interrupted,
        };
        let (closed, _) = self.write(|tx| {
            let record = finish_in(tx, origin, occurrence, version, state, now)?;
            Ok((record.is_some(), record.into_iter().collect()))
        })?;
        Ok(closed)
    }

    /// One user decision for every missed occurrence of a schedule version. Running them means
    /// one catch-up run: the latest occurrence is queued and the earlier ones are skipped. All
    /// of them pass the current-revision check together.
    pub(crate) fn decide_missed(
        &self,
        origin: &str,
        occurrences: &[Occurrence],
        version: &str,
        run: bool,
        now: i64,
    ) -> Result<bool> {
        let latest = occurrences.iter().map(|occurrence| occurrence.due_ms).max();
        let (added, _) = self.write(|tx| {
            let mut pending = std::collections::BTreeMap::new();
            for occurrence in occurrences {
                if occurrence.manual_id.is_some() || !eligible(tx, occurrence, version, now)? {
                    return Ok((false, vec![]));
                }
                let state = if run && Some(occurrence.due_ms) == latest {
                    RunState::Requested
                } else {
                    RunState::Skipped
                };
                match run_in(tx, occurrence)? {
                    None => {
                        pending.insert(occurrence, state);
                    }
                    Some(previous) if previous.version == version && previous.state == state => {}
                    Some(_) => return Ok((false, vec![])),
                }
            }
            let records = pending
                .into_iter()
                .map(|(occurrence, state)| append_run(tx, origin, occurrence, version, state, now))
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
    fn one_missed_decision_runs_the_latest_and_a_revision_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let s = create(&store);
        let early = occurrence(&s, 0);
        let late = occurrence(&s, 3_600_000);
        let batch = [early.clone(), late.clone()];
        let state = |occurrence| store.run(occurrence).unwrap().map(|run| run.state);
        assert!(
            !store
                .decide_missed("a", &batch, &s.version, true, 1)
                .unwrap()
        );
        assert!(store.runs().unwrap().is_empty());
        let decide = |run| {
            store
                .decide_missed("a", &batch, &s.version, run, 3_600_000)
                .unwrap()
        };
        assert!(decide(true));
        assert_eq!(state(&early), Some(RunState::Skipped));
        assert_eq!(state(&late), Some(RunState::Requested));
        assert!(!decide(true));
        assert!(!decide(false));
        let paused = store
            .set_schedule_status("a", &s.id, ScheduleStatus::Paused, 3_600_001)
            .unwrap();
        assert_eq!(paused.revision, 2);
        assert_eq!(state(&late), Some(RunState::Skipped));
        let claim = |occurrence, version: &str, now| {
            store.claim_run("a", occurrence, version, &[], now).unwrap()
        };
        assert!(!claim(&late, &s.version, 3_600_002));
        let resumed = store
            .set_schedule_status("a", &s.id, ScheduleStatus::Active, 7_200_000)
            .unwrap();
        assert!(store.requested_runs().unwrap().is_empty());
        assert!(!claim(&late, &resumed.version, 7_200_001));
        assert!(claim(
            &occurrence(&s, 7_200_000),
            &resumed.version,
            7_200_001
        ));
    }

    #[test]
    fn a_claim_skips_the_older_occurrences_it_stands_in_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).unwrap();
        let s = create(&store);
        let [first, second, latest] = [0, 3_600_000, 7_200_000].map(|due| occurrence(&s, due));
        let now = 7_200_001;
        assert!(store.claim_run("b", &first, &s.version, &[], now).unwrap());
        let older = [first.clone(), second.clone()];
        assert!(
            store
                .claim_run("a", &latest, &s.version, &older, now)
                .unwrap()
        );
        let state = |occurrence| store.run(occurrence).unwrap().unwrap().state;
        assert_eq!(state(&first), RunState::Started);
        assert_eq!(state(&second), RunState::Skipped);
        assert_eq!(state(&latest), RunState::Started);
        let records = store.counts().unwrap().records;
        assert!(
            !store
                .claim_run("a", &latest, &s.version, &older, now)
                .unwrap()
        );
        assert_eq!(store.counts().unwrap().records, records);

        // A run stopped before it reached the runtime settles its backlog the same way.
        let [third, fourth] = [10_800_000, 14_400_000].map(|due| occurrence(&s, due));
        let older = [third.clone()];
        let stopped = store.decline_run("a", &fourth, &s.version, &older, None, 14_400_000);
        assert!(stopped.unwrap());
        assert_eq!(state(&third), RunState::Skipped);
        assert_eq!(state(&fourth), RunState::Skipped);
    }

    #[test]
    fn only_dispatching_host_can_finish_and_restart_never_redispatches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = Store::open(&path).unwrap();
        let s = create(&store);
        assert!(store.conversation("chat").unwrap().is_some());
        let due = occurrence(&s, 0);
        assert!(store.claim_run("a", &due, &s.version, &[], 1).unwrap());
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(!store.claim_run("a", &due, &s.version, &[], 2).unwrap());
        assert!(!store.finish_run("b", &due, &s.version, None, 2).unwrap());
        store
            .set_schedule_status("a", &s.id, ScheduleStatus::Removed, 3)
            .unwrap();
        assert!(store.finish_run("a", &due, &s.version, None, 4).unwrap());
        assert!(!store.finish_run("a", &due, &s.version, None, 5).unwrap());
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
            .commit_turn(origin, None, &turn, &[], "session", Some(&s.version))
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
        assert!(!store.claim_run("a", &manual, &s.version, &[], 0).unwrap());
        assert!(store.request_run("a", &manual, &s.version, 0).unwrap());
        assert_eq!(store.requested_runs().unwrap().len(), 1);
        assert!(store.claim_run("b", &manual, &s.version, &[], 0).unwrap());
        assert!(store.requested_runs().unwrap().is_empty());
        assert!(
            store
                .claim_run("a", &occurrence(&s, 0), &s.version, &[], 0)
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
            assert!(store.claim_run(origin, &due, &s.version, &[], 1).unwrap());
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
