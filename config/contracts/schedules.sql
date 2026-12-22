-- Schedule projections. `requested_schedule_runs` indexes queued runs: the literal rank in
-- its predicate is `REQUESTED` in crates/evy-host/src/store/schedules.rs, and
-- schedule-queries.sql spells the same predicate so SQLite can use the partial index.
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
