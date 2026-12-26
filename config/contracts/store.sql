-- Local store schema (records, projections, settings, runtime sessions).
-- Applied on every open; every statement must stay idempotent.
CREATE TABLE IF NOT EXISTS records (
    id TEXT PRIMARY KEY, origin TEXT NOT NULL, seq INTEGER NOT NULL,
    kind TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(origin, seq));
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS turns (
    id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, parent_turn_id TEXT, runtime TEXT NOT NULL,
    model TEXT NOT NULL, user_text TEXT NOT NULL, assistant_text TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL, completed_at_ms INTEGER NOT NULL, origin TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS turns_by_conversation ON turns(conversation_id, completed_at_ms, id);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runtime_sessions (
    conversation_id TEXT NOT NULL, runtime TEXT NOT NULL, session_id TEXT NOT NULL,
    seen_hash TEXT NOT NULL, dirty INTEGER NOT NULL CHECK (dirty IN (0, 1)),
    PRIMARY KEY (conversation_id, runtime));

-- The messages I sent while EVY was working, by `position` the next one to run first. Never synced:
-- only `records` is. One with a `turn_id` is part of that turn, which has not ended.
CREATE TABLE IF NOT EXISTS waiting_prompts (
    position INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, conversation_id TEXT NOT NULL,
    text TEXT NOT NULL, turn_id TEXT);

-- What each task that has not ended asked to do, in order. `step` is what I am shown of it, `answer` is
-- mine about an unsure change, and `result` is what a tool of EVY's own answered. Never synced.
CREATE TABLE IF NOT EXISTS task_operations (
    operation TEXT PRIMARY KEY, turn_id TEXT NOT NULL, position INTEGER NOT NULL,
    tool TEXT NOT NULL, digest TEXT NOT NULL, step TEXT NOT NULL,
    reads INTEGER NOT NULL CHECK (reads IN (0, 1)),
    unsure INTEGER NOT NULL DEFAULT 0 CHECK (unsure IN (0, 1)), answer TEXT, result TEXT);
CREATE INDEX IF NOT EXISTS task_operations_by_turn ON task_operations(turn_id, position);

-- The programs EVY uses that are not in its own folder, and who installed each. Never synced.
CREATE TABLE IF NOT EXISTS installed_programs (
    tool TEXT PRIMARY KEY, program TEXT NOT NULL, version TEXT,
    source TEXT NOT NULL CHECK (source IN ('found', 'installed_by_evy')));

-- What EVY knows of the newer versions of each tool, and the last update that failed. Never synced.
CREATE TABLE IF NOT EXISTS tool_updates (
    tool TEXT PRIMARY KEY, latest TEXT, checked_at_ms INTEGER, failed_version TEXT, failure TEXT);

-- What EVY said or asked in a conversation, one row for each message, changed in place. Never synced:
-- another computer ends its session at a kind of record it does not know.
CREATE TABLE IF NOT EXISTS evy_messages (
    id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
    kind TEXT NOT NULL, subject TEXT NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL,
    progress TEXT, buttons TEXT NOT NULL, details TEXT,
    open INTEGER NOT NULL CHECK (open IN (0, 1)));
CREATE INDEX IF NOT EXISTS evy_messages_by_conversation
    ON evy_messages(conversation_id, created_at_ms, id);
CREATE INDEX IF NOT EXISTS evy_messages_by_subject ON evy_messages(kind, subject, created_at_ms);
CREATE UNIQUE INDEX IF NOT EXISTS evy_messages_open ON evy_messages(kind, subject) WHERE open = 1;
-- How far each fix is that a message tells of.
CREATE TABLE IF NOT EXISTS evy_fixes (message_id TEXT PRIMARY KEY, record TEXT NOT NULL);
