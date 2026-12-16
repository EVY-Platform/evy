-- Permission store schema (`permissions/permissions.sqlite3`): saved grants, operation records
-- with the authority each relies on, and audit events. Kept apart from the chat store, sync,
-- exports and every runtime mount.
--
-- Each `-- version: N` section takes the schema from N-1 to N in one transaction and records N
-- in `user_version`. A shipped section is never edited: add the next one instead. A database
-- whose version is above the last section here is refused, never reset.
--
-- The words stored in `kind`, `category`, `state`, `source`, `reason` and `outcome` are the wire
-- names in permissions.json and permission-store.json. Audit rows hold no content: no prompts,
-- addresses, recipients, amounts, bodies, secrets or parameter digests.

-- version: 1
CREATE TABLE grants (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    host TEXT NOT NULL,
    account TEXT,
    account_label TEXT,
    category TEXT NOT NULL,
    kind TEXT NOT NULL,
    selector TEXT,
    operation TEXT,
    policy_version INTEGER NOT NULL,
    issued_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    disconnected_at_ms INTEGER
) STRICT;
CREATE INDEX grants_by_subject ON grants(owner, host);
CREATE INDEX grants_by_account ON grants(account);
CREATE TABLE operations (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    host TEXT NOT NULL,
    generation INTEGER NOT NULL,
    kind TEXT NOT NULL,
    category TEXT NOT NULL,
    digest TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    state TEXT NOT NULL,
    no_effect INTEGER NOT NULL,
    provider_ref TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX operations_by_state ON operations(state);
CREATE TABLE authorities (
    operation TEXT NOT NULL REFERENCES operations(id),
    kind TEXT NOT NULL,
    source TEXT NOT NULL,
    grant_id TEXT REFERENCES grants(id),
    expires_at_ms INTEGER,
    spent INTEGER NOT NULL,
    PRIMARY KEY (operation, kind)
) STRICT;
CREATE INDEX authorities_by_grant ON authorities(grant_id) WHERE grant_id IS NOT NULL;
CREATE TABLE audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    operation TEXT,
    grant_id TEXT,
    generation INTEGER,
    kind TEXT,
    category TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    source TEXT NOT NULL,
    reason TEXT,
    outcome TEXT NOT NULL
) STRICT;
CREATE INDEX audit_by_time ON audit(ts_ms);

-- version: 2
-- Set once at issue. The store backfills legacy grants from their original issue time.
ALTER TABLE grants ADD COLUMN expires_at_ms INTEGER;

-- version: 3
-- Which answer required each check (`check_sources` in permission-store.json): the decision
-- table, the local classifier or both. Empty for events and authorities that concern no check,
-- and for rows written before the classifier joined the table.
ALTER TABLE audit ADD COLUMN check_source TEXT;
ALTER TABLE authorities ADD COLUMN check_source TEXT;
