//! Immutable schedule revisions and occurrence events share the normal replicated log.
//! SQL projects them in deterministic order, including histories received after a partition.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::de::DeserializeOwned;

use super::{Store, append_conversation_if_absent, append_in};
use crate::contracts::{SCHEDULE_QUERIES, STORAGE};
use crate::record::{ConversationBody, Record, RecordKind, new_id};
use crate::schedule::{Occurrence, Recurrence, Run, RunEvent, RunState, Schedule, ScheduleStatus};

pub(super) fn project_schedule(tx: &Transaction<'_>, schedule: &Schedule) -> Result<()> {
    ensure!(
        schedule.revision > 0 && i64::try_from(schedule.revision).is_ok(),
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

/// From here up, the occurrence reached a runtime.
fn started() -> u8 {
    STORAGE.run_ranks.started
}

// The strongest evidence wins (`run_ranks` in storage.json). A reported completion is
// authoritative even when a different partition marked a dispatch interrupted or skipped. Ties
// use an immutable event ID. schedule-queries.sql spells a queued request as the literal rank so
// it can use the partial index.
fn precedence(state: &RunState) -> u8 {
    let ranks = &STORAGE.run_ranks;
    match state {
        RunState::Requested => ranks.requested,
        RunState::Skipped => ranks.skipped,
        RunState::Started => ranks.started,
        RunState::Interrupted => ranks.interrupted,
        RunState::Failed { .. } => ranks.failed,
        RunState::Completed { .. } => ranks.completed,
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
    let rank = precedence(&run.state);
    let turn_id = if let RunState::Completed { turn_id } = &run.state {
        tx.execute(
            "INSERT INTO schedule_results (turn_id,occurrence) VALUES (?1,?2)",
            params![turn_id, occurrence],
        )?;
        Some(turn_id)
    } else {
        None
    };
    if rank >= started() {
        tx.execute(
            &SCHEDULE_QUERIES.upsert_attempt,
            params![occurrence, run.version, run.host, rank],
        )?;
    }
    tx.execute(
        &SCHEDULE_QUERIES.upsert_run,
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
    let queued: Vec<Run> = bodies(tx, &SCHEDULE_QUERIES.queued_for_schedule, [&schedule.id])?;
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
    let open: bool = tx.query_row(
        &SCHEDULE_QUERIES.attempt_open,
        params![
            serde_json::to_string(occurrence)?,
            version,
            origin,
            started()
        ],
        |row| row.get(0),
    )?;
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
        bodies(&self.lock(), &SCHEDULE_QUERIES.requested_runs, [])
    }

    /// Includes this host's unsettled attempts even if a partition already reported a stronger
    /// result for the same occurrence. On restart these attempts require an Interrupted event.
    pub(crate) fn open_attempts(&self, origin: &str) -> Result<Vec<(Occurrence, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(&SCHEDULE_QUERIES.open_attempts)?;
        let rows = stmt.query_map(params![origin, started()], |row| {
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

    pub(crate) fn update_schedule(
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
            prompt.clone_into(&mut schedule.prompt);
            save_revision(tx, origin, schedule, now)
        })?;
        Ok(schedule)
    }

    pub(crate) fn set_schedule_status(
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
        superseded: &[Occurrence],
        now: i64,
    ) -> Result<bool> {
        self.open_run(
            origin,
            occurrence,
            version,
            RunState::Requested,
            superseded,
            now,
        )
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
            Some(error) => RunState::Failed {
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
}

/// `config/fixtures/host/schedules.json`.
#[cfg(test)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TestFixture {
    hourly: HourlyFixture,
    hour_ms: i64,
    hosts: [String; 2],
    page_size: usize,
    paused_revision: u64,
    manual_id: String,
    edits: EditsFixture,
    scheduled_turn: ScheduledTurnFixture,
}

#[cfg(test)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HourlyFixture {
    host: String,
    conversation_id: String,
    title: String,
    start_local: String,
    timezone: String,
    prompt: String,
    created_at_ms: i64,
}

#[cfg(test)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EditsFixture {
    prompt: String,
    blank_prompt: String,
    removed_prompt: String,
}

#[cfg(test)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduledTurnFixture {
    /// `{origin}` is the host that ran it.
    id: String,
    model: String,
    user_text: String,
    session: String,
    started_at_ms: i64,
    completed_at_ms: i64,
}

#[cfg(test)]
static TEST_FX: std::sync::LazyLock<TestFixture> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/schedules.json"
    ))
    .unwrap()
});

#[cfg(test)]
impl Store {
    /// An hourly schedule from the epoch, created by the fixture's host in its chat.
    pub(crate) fn hourly_fixture(&self) -> Schedule {
        let h = &TEST_FX.hourly;
        let conversation = ConversationBody {
            id: h.conversation_id.clone(),
            title: h.title.clone(),
            created_at_ms: h.created_at_ms,
        };
        let recurrence = Recurrence {
            frequency: crate::schedule::Frequency::Hourly,
            start_local: h.start_local.clone(),
            timezone: h.timezone.clone(),
        };
        self.create_schedule(
            &h.host,
            &conversation,
            recurrence,
            &h.prompt,
            h.created_at_ms,
        )
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::TurnBody;
    use crate::runtime::RuntimeKind;
    use crate::schedule::Frequency;
    use crate::store::InsertOutcome;

    fn fx() -> &'static TestFixture {
        &TEST_FX
    }

    /// The two hosts of these tests; the first created the hourly schedule.
    fn hosts() -> (&'static str, &'static str) {
        let [a, b] = fx().hosts.each_ref().map(String::as_str);
        (a, b)
    }

    fn occurrence(schedule: &Schedule, due_ms: i64) -> Occurrence {
        Occurrence::due(&schedule.id, due_ms)
    }

    fn peer_copy(from: &Store, to: &Store, origin: &str) {
        for r in from.records_after(origin, 0, fx().page_size).unwrap() {
            assert!(matches!(
                to.insert_remote(&r).unwrap(),
                InsertOutcome::Inserted | InsertOutcome::Duplicate
            ));
        }
    }

    #[test]
    fn one_missed_decision_runs_the_latest_and_a_revision_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let s = store.hourly_fixture();
        let (a, _) = hosts();
        let hour = fx().hour_ms;
        let early = occurrence(&s, 0);
        let late = occurrence(&s, hour);
        let older = [early.clone()];
        let state = |occurrence| store.run(occurrence).unwrap().map(|run| run.state);
        let run_latest = |now| {
            store
                .request_run(a, &late, &s.version, &older, now)
                .unwrap()
        };
        // Not due yet: nothing is queued and nothing is skipped.
        assert!(!run_latest(1));
        assert!(store.runs().unwrap().is_empty());
        assert!(run_latest(hour));
        assert_eq!(state(&early), Some(RunState::Skipped));
        assert_eq!(state(&late), Some(RunState::Requested));
        assert!(!run_latest(hour));
        let paused = store
            .set_schedule_status(a, &s.id, ScheduleStatus::Paused, hour + 1)
            .unwrap();
        assert_eq!(paused.revision, fx().paused_revision);
        assert_eq!(state(&late), Some(RunState::Skipped));
        let claim = |occurrence, version: &str, now| {
            store.claim_run(a, occurrence, version, &[], now).unwrap()
        };
        assert!(!claim(&late, &s.version, hour + 2));
        let resumed = store
            .set_schedule_status(a, &s.id, ScheduleStatus::Active, 2 * hour)
            .unwrap();
        assert!(store.requested_runs().unwrap().is_empty());
        assert!(!claim(&late, &resumed.version, 2 * hour + 1));
        assert!(claim(
            &occurrence(&s, 2 * hour),
            &resumed.version,
            2 * hour + 1
        ));
    }

    #[test]
    fn a_claim_skips_the_older_occurrences_it_stands_in_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let s = store.hourly_fixture();
        let (a, b) = hosts();
        let hour = fx().hour_ms;
        let [first, second, latest] = [0, 1, 2].map(|h| occurrence(&s, h * hour));
        let now = 2 * hour + 1;
        assert!(store.claim_run(b, &first, &s.version, &[], now).unwrap());
        let older = [first.clone(), second.clone()];
        assert!(
            store
                .claim_run(a, &latest, &s.version, &older, now)
                .unwrap()
        );
        let state = |occurrence| store.run(occurrence).unwrap().unwrap().state;
        assert_eq!(state(&first), RunState::Started);
        assert_eq!(state(&second), RunState::Skipped);
        assert_eq!(state(&latest), RunState::Started);
        let records = store.counts().unwrap().records;
        assert!(
            !store
                .claim_run(a, &latest, &s.version, &older, now)
                .unwrap()
        );
        assert_eq!(store.counts().unwrap().records, records);

        // A run stopped before it reached the runtime settles its backlog the same way.
        let [third, fourth] = [3, 4].map(|h| occurrence(&s, h * hour));
        let older = [third.clone()];
        let stopped = store.decline_run(a, &fourth, &s.version, &older, None, 4 * hour);
        assert!(stopped.unwrap());
        assert_eq!(state(&third), RunState::Skipped);
        assert_eq!(state(&fourth), RunState::Skipped);
    }

    #[test]
    fn only_dispatching_host_can_finish_and_restart_never_redispatches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store =
            Store::open(&path, &crate::config::Settings::defaults().engine().store).unwrap();
        let s = store.hourly_fixture();
        let (a, b) = hosts();
        let due = occurrence(&s, 0);
        assert!(store.claim_run(a, &due, &s.version, &[], 1).unwrap());
        drop(store);
        let store =
            Store::open(&path, &crate::config::Settings::defaults().engine().store).unwrap();
        assert!(!store.claim_run(a, &due, &s.version, &[], 2).unwrap());
        assert!(!store.finish_run(b, &due, &s.version, None, 2).unwrap());
        store
            .set_schedule_status(a, &s.id, ScheduleStatus::Removed, 3)
            .unwrap();
        assert!(store.finish_run(a, &due, &s.version, None, 4).unwrap());
        assert!(!store.finish_run(a, &due, &s.version, None, 5).unwrap());
    }

    fn finish(store: &Store, origin: &str, s: &Schedule, due: &Occurrence) {
        let t = &fx().scheduled_turn;
        let turn = TurnBody {
            id: crate::contracts::fill(&t.id, &[("origin", origin)]),
            conversation_id: s.conversation_id.clone(),
            parent_turn_id: None,
            runtime: RuntimeKind::Pi,
            model: t.model.clone(),
            user_text: t.user_text.clone(),
            assistant_text: origin.into(),
            tool_activity: vec![],
            scheduled: Some(due.clone()),
            started_at_ms: t.started_at_ms,
            completed_at_ms: t.completed_at_ms,
        };
        store
            .commit_turn(origin, None, &turn, &[], &t.session, Some(&s.version))
            .unwrap();
    }

    #[test]
    fn edits_keep_the_destination_and_paused_state_and_fail_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let s = store.hourly_fixture();
        let (a, _) = hosts();
        let edits = &fx().edits;
        let paused = store
            .set_schedule_status(a, &s.id, ScheduleStatus::Paused, 1)
            .unwrap();
        let mut recurrence = s.recurrence.clone();
        recurrence.frequency = Frequency::Weekly;
        let edited = store
            .update_schedule(a, &s.id, recurrence.clone(), &edits.prompt, 2)
            .unwrap();
        assert_eq!(edited.revision, paused.revision + 1);
        assert_ne!(edited.version, paused.version);
        assert_eq!(edited.conversation_id, s.conversation_id);
        assert_eq!(edited.status, ScheduleStatus::Paused);
        assert_eq!(
            store
                .update_schedule(a, &s.id, recurrence.clone(), &edits.prompt, 3)
                .unwrap(),
            edited
        );
        assert!(
            store
                .update_schedule(a, &s.id, recurrence.clone(), &edits.blank_prompt, 4)
                .is_err()
        );
        assert_eq!(store.schedule(&s.id).unwrap(), Some(edited));
        store
            .set_schedule_status(a, &s.id, ScheduleStatus::Removed, 5)
            .unwrap();
        assert!(
            store
                .update_schedule(a, &s.id, recurrence, &edits.removed_prompt, 6)
                .is_err()
        );
    }

    #[test]
    fn manual_requests_are_independent_and_require_an_explicit_request() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            &dir.path().join("db"),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let s = store.hourly_fixture();
        let (a, b) = hosts();
        let mut manual = occurrence(&s, 0);
        manual.manual_id = Some(fx().manual_id.clone());
        assert!(!store.claim_run(a, &manual, &s.version, &[], 0).unwrap());
        assert!(store.request_run(a, &manual, &s.version, &[], 0).unwrap());
        assert_eq!(store.requested_runs().unwrap().len(), 1);
        assert!(store.claim_run(b, &manual, &s.version, &[], 0).unwrap());
        assert!(store.requested_runs().unwrap().is_empty());
        assert!(
            store
                .claim_run(a, &occurrence(&s, 0), &s.version, &[], 0)
                .unwrap()
        );
        assert_eq!(store.open_attempts(b).unwrap(), vec![(manual, s.version)]);
    }

    #[test]
    fn partitions_merge_both_attempts_but_only_one_chat_result() {
        let dir = tempfile::tempdir().unwrap();
        let (host_a, host_b) = hosts();
        let a = Store::open(
            &dir.path().join(host_a),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let b = Store::open(
            &dir.path().join(host_b),
            &crate::config::Settings::defaults().engine().store,
        )
        .unwrap();
        let s = a.hourly_fixture();
        let due = occurrence(&s, 0);
        peer_copy(&a, &b, host_a);
        for (store, origin) in [(&a, host_a), (&b, host_b)] {
            assert!(store.claim_run(origin, &due, &s.version, &[], 1).unwrap());
            finish(store, origin, &s, &due);
        }
        a.set_schedule_status(host_a, &s.id, ScheduleStatus::Paused, 2)
            .unwrap();
        a.set_schedule_status(host_a, &s.id, ScheduleStatus::Active, 3)
            .unwrap();
        b.set_schedule_status(host_b, &s.id, ScheduleStatus::Removed, 2)
            .unwrap();
        peer_copy(&a, &b, host_a);
        peer_copy(&b, &a, host_b);
        assert_eq!(a.schedule(&s.id).unwrap(), b.schedule(&s.id).unwrap());
        assert_eq!(
            a.schedule(&s.id).unwrap().unwrap().status,
            ScheduleStatus::Removed
        );
        assert_eq!(a.run(&due).unwrap(), b.run(&due).unwrap());
        let chat = s.conversation_id.as_str();
        assert_eq!(a.turn_ids(chat).unwrap(), b.turn_ids(chat).unwrap());
        assert_eq!(a.conversation(chat).unwrap().unwrap().turn_count, 1);
        assert_eq!(a.turns(chat).unwrap().len(), 1);
        assert_eq!(a.counts().unwrap().turns, 2); // both audit records survive
    }

    /// Run precedence recorded at the starting revision: the ranks are stored in SQLite, so a
    /// change would reorder runs already on disk (`config/fixtures/host/compat/schedules.json`).
    #[test]
    fn run_ranks_match_the_recorded_values() {
        let golden: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/compat/schedules.json"
        ))
        .unwrap();
        for case in golden["run_status_codes_check"].as_array().unwrap() {
            let state: RunState = serde_json::from_value(case["state"].clone()).unwrap();
            assert_eq!(precedence(&state), case["rank"], "{case}");
        }
        assert_eq!(started(), golden["run_status_codes"]["started"]);
    }
}
