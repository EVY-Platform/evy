-- Rank-sensitive schedule queries. Each statement follows a `-- name:` line. A queued run is
-- spelled `rank=0` (`REQUESTED` in crates/evy-host/src/store/schedules.rs) to match the partial
-- index in schedules.sql; `?N` parameters are bound by the store.

-- name: upsert_attempt
INSERT INTO schedule_attempts (occurrence,version,host,rank) VALUES (?1,?2,?3,?4)
 ON CONFLICT(occurrence,version,host) DO UPDATE SET rank=MAX(rank,excluded.rank)

-- name: upsert_run
INSERT INTO schedule_runs (occurrence,rank,event_id,body,turn_id) VALUES (?1,?2,?3,?4,?5)
 ON CONFLICT(occurrence) DO UPDATE SET rank=excluded.rank,event_id=excluded.event_id,
    body=excluded.body,turn_id=excluded.turn_id
 WHERE (excluded.rank,excluded.event_id) > (schedule_runs.rank,schedule_runs.event_id)

-- name: queued_for_schedule
SELECT body FROM schedule_runs
 WHERE rank=0 AND json_extract(body,'$.occurrence.schedule_id')=?1

-- name: requested_runs
SELECT r.body FROM schedule_runs r JOIN schedules s
 ON s.id=json_extract(r.body,'$.occurrence.schedule_id')
    AND s.version=json_extract(r.body,'$.version')
 WHERE r.rank=0 AND json_extract(s.body,'$.status')='active'
 ORDER BY r.occurrence

-- name: attempt_open
SELECT EXISTS(SELECT 1 FROM schedule_attempts WHERE occurrence=?1 AND version=?2 AND host=?3 AND rank=?4)

-- name: open_attempts
SELECT occurrence,version FROM schedule_attempts WHERE host=?1 AND rank=?2
