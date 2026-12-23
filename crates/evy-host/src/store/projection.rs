//! The schedule projections: schedule revisions and run events, in deterministic order whatever
//! order they arrive in, and the named queries on them.

use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use evy_contracts::record::Record;
use evy_contracts::schedule::{RunEvent, RunState, Schedule, ScheduleStatus};
use evy_contracts::{SCHEDULES_SQL, wire_name};
use rusqlite::{Transaction, params};
use serde::Deserialize;

const SCHEDULE_QUERIES_SQL: &str =
    include_str!("../../../../config/contracts/schedule-queries.sql");
pub(crate) static SCHEDULE_QUERIES: LazyLock<ScheduleQueries> = LazyLock::new(|| {
    ScheduleQueries::parse(SCHEDULE_QUERIES_SQL)
        .and_then(|queries| queries.validate().map(|()| queries))
        .unwrap_or_else(|e| {
            panic!("packaged config/contracts/schedule-queries.sql is invalid: {e:#}")
        })
});

/// `config/contracts/schedule-queries.sql`: rank-sensitive statements, by `-- name:`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduleQueries {
    pub upsert_attempt: String,
    pub upsert_run: String,
    pub queued_for_schedule: String,
    pub requested_runs: String,
    pub attempt_open: String,
    pub open_attempts: String,
}

impl ScheduleQueries {
    fn parse(text: &str) -> Result<Self> {
        let mut queries = serde_json::Map::new();
        let mut current: Option<(String, String)> = None;
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("-- name:") {
                if let Some((name, sql)) = current.take() {
                    queries.insert(name, sql.trim().into());
                }
                let name = name.trim().to_owned();
                if queries.contains_key(&name) {
                    bail!("query {name} is defined twice");
                }
                current = Some((name, String::new()));
            } else if let Some((_, sql)) = current.as_mut() {
                sql.push_str(line);
                sql.push('\n');
            }
        }
        if let Some((name, sql)) = current {
            queries.insert(name, sql.trim().into());
        }
        Ok(serde_json::from_value(serde_json::Value::Object(queries))?)
    }

    fn validate(&self) -> Result<()> {
        let queued = format!("rank={REQUESTED}");
        for (name, sql) in [
            ("schedules.sql", SCHEDULES_SQL),
            ("queued_for_schedule", self.queued_for_schedule.as_str()),
            ("requested_runs", self.requested_runs.as_str()),
        ] {
            ensure!(
                sql.contains(&queued),
                "{name} must spell a queued run as {queued} to use the partial index"
            );
        }
        let active = format!("'{}'", wire_name(&ScheduleStatus::Active));
        ensure!(
            self.requested_runs.contains(&active),
            "requested_runs must filter on the {active} status"
        );
        Ok(())
    }
}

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

/// The rank of a queued request. schedules.sql and schedule-queries.sql spell it as the literal
/// `rank=0` so they can use the partial index.
const REQUESTED: u8 = 0;

/// From here up, the occurrence reached a runtime.
pub(super) const STARTED: u8 = 2;

// The strongest evidence wins. A reported completion is authoritative even when a different
// partition marked a dispatch interrupted or skipped. Ties use an immutable event ID.
fn precedence(state: &RunState) -> u8 {
    match state {
        RunState::Requested => REQUESTED,
        RunState::Skipped => 1,
        RunState::Started => STARTED,
        RunState::Interrupted => 3,
        RunState::Failed { .. } => 4,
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
    if rank >= STARTED {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_queries_reject_unknown_missing_and_repeated_names() {
        let text = SCHEDULE_QUERIES_SQL;
        assert!(ScheduleQueries::parse(text).is_ok());
        let extra = format!("{text}\n-- name: surprise\nSELECT 1\n");
        assert!(ScheduleQueries::parse(&extra).is_err());
        let repeated = format!("{text}\n-- name: open_attempts\nSELECT 1\n");
        assert!(ScheduleQueries::parse(&repeated).is_err());
        let missing = text.replace("-- name: open_attempts", "-- open attempts");
        assert!(ScheduleQueries::parse(&missing).is_err());
    }

    #[test]
    fn queued_runs_share_the_index_predicate() {
        let mut queries = ScheduleQueries::parse(SCHEDULE_QUERIES_SQL).unwrap();
        queries.requested_runs = queries.requested_runs.replace("rank=0", "rank<1");
        assert!(queries.validate().is_err());
    }
}
