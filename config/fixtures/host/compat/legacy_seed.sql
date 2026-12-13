PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE records (
    id TEXT PRIMARY KEY, origin TEXT NOT NULL, seq INTEGER NOT NULL,
    kind TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(origin, seq));
INSERT INTO records VALUES('conv-1','aaaa0000',1,'conversation','{"id":"conv-1","title":"Quiz chat","created_at_ms":1765000000000}');
INSERT INTO records VALUES('turn-1','aaaa0000',2,'turn','{"id":"turn-1","conversation_id":"conv-1","parent_turn_id":null,"runtime":"pi","model":"model-x","user_text":"Hello there","assistant_text":"Hi! How can I help?","started_at_ms":1765000005000,"completed_at_ms":1765000010000}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000001','aaaa0000',3,'schedule','{"id":"00000000-0000-7000-8000-000000000002","version":"00000000-0000-7000-8000-000000000001","revision":1,"status":"active","recurrence":{"frequency":"hourly","start_local":"2025-12-06T00:00","timezone":"UTC"},"prompt":"Check the news","conversation_id":"conv-1","effective_ms":1765000000000}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000003','aaaa0000',4,'schedule','{"id":"00000000-0000-7000-8000-000000000004","version":"00000000-0000-7000-8000-000000000003","revision":1,"status":"active","recurrence":{"frequency":"daily","start_local":"2026-12-13T09:00","timezone":"Australia/Sydney"},"prompt":"Water the plants","conversation_id":"conv-1","effective_ms":1765000001000}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000005','aaaa0000',5,'schedule','{"id":"00000000-0000-7000-8000-000000000004","version":"00000000-0000-7000-8000-000000000005","revision":2,"status":"paused","recurrence":{"frequency":"daily","start_local":"2026-12-13T09:00","timezone":"Australia/Sydney"},"prompt":"Water the plants","conversation_id":"conv-1","effective_ms":1765000002000}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000006','aaaa0000',6,'run','{"id":"00000000-0000-7000-8000-000000000006","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765000800000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"requested","at_ms":1765020000000,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000007','aaaa0000',7,'run','{"id":"00000000-0000-7000-8000-000000000007","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765004400000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"skipped","at_ms":1765020000000,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000008','aaaa0000',8,'run','{"id":"00000000-0000-7000-8000-000000000008","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765008000000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"started","at_ms":1765020000000,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000009','aaaa0000',9,'run','{"id":"00000000-0000-7000-8000-000000000009","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765008000000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"interrupted","at_ms":1765020000001,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000010','aaaa0000',10,'run','{"id":"00000000-0000-7000-8000-000000000010","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765011600000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"started","at_ms":1765020000000,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000011','aaaa0000',11,'run','{"id":"00000000-0000-7000-8000-000000000011","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765011600000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":{"failed":{"error":"boom"}},"at_ms":1765020000002,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000012','aaaa0000',12,'run','{"id":"00000000-0000-7000-8000-000000000012","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"started","at_ms":1765020000000,"host":"aaaa0000"}');
INSERT INTO records VALUES('turn-2','aaaa0000',13,'turn','{"id":"turn-2","conversation_id":"conv-1","parent_turn_id":null,"runtime":"pi","model":"model-x","user_text":"Check the news","assistant_text":"Nothing new today.","scheduled":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null},"started_at_ms":1765020000000,"completed_at_ms":1765020003000}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000013','aaaa0000',14,'run','{"id":"00000000-0000-7000-8000-000000000013","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":{"completed":{"turn_id":"turn-2"}},"at_ms":1765020003000,"host":"aaaa0000"}');
INSERT INTO records VALUES('00000000-0000-7000-8000-000000000014','aaaa0000',15,'run','{"id":"00000000-0000-7000-8000-000000000014","occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765018800000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"started","at_ms":1765020000000,"host":"aaaa0000"}');
CREATE TABLE conversations (
    id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL);
INSERT INTO conversations VALUES('conv-1','Quiz chat',1765000000000,1765020003000);
CREATE TABLE turns (
    id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, parent_turn_id TEXT, runtime TEXT NOT NULL,
    model TEXT NOT NULL, user_text TEXT NOT NULL, assistant_text TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL, completed_at_ms INTEGER NOT NULL, origin TEXT NOT NULL);
INSERT INTO turns VALUES('turn-1','conv-1',NULL,'pi','model-x','Hello there','Hi! How can I help?',1765000005000,1765000010000,'aaaa0000');
INSERT INTO turns VALUES('turn-2','conv-1',NULL,'pi','model-x','Check the news','Nothing new today.',1765020000000,1765020003000,'aaaa0000');
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO settings VALUES('selected_runtime','pi');
INSERT INTO settings VALUES('peers','["bbbb0000"]');
INSERT INTO settings VALUES('name','Laptop');
CREATE TABLE runtime_sessions (
    conversation_id TEXT NOT NULL, runtime TEXT NOT NULL, session_id TEXT NOT NULL,
    seen_hash TEXT NOT NULL, dirty INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (conversation_id, runtime));
INSERT INTO runtime_sessions VALUES('conv-1','pi','evy-seed-session-2','026701a7484fbf7e76f0939516b7f036600533e6f60a22abfaef0f44df060a0b',0);
CREATE TABLE schedules (
    id TEXT PRIMARY KEY, version TEXT NOT NULL, revision INTEGER NOT NULL,
    removed INTEGER NOT NULL, body TEXT NOT NULL);
INSERT INTO schedules VALUES('00000000-0000-7000-8000-000000000002','00000000-0000-7000-8000-000000000001',1,0,'{"id":"00000000-0000-7000-8000-000000000002","version":"00000000-0000-7000-8000-000000000001","revision":1,"status":"active","recurrence":{"frequency":"hourly","start_local":"2025-12-06T00:00","timezone":"UTC"},"prompt":"Check the news","conversation_id":"conv-1","effective_ms":1765000000000}');
INSERT INTO schedules VALUES('00000000-0000-7000-8000-000000000004','00000000-0000-7000-8000-000000000005',2,0,'{"id":"00000000-0000-7000-8000-000000000004","version":"00000000-0000-7000-8000-000000000005","revision":2,"status":"paused","recurrence":{"frequency":"daily","start_local":"2026-12-13T09:00","timezone":"Australia/Sydney"},"prompt":"Water the plants","conversation_id":"conv-1","effective_ms":1765000002000}');
CREATE TABLE schedule_runs (
    occurrence TEXT PRIMARY KEY, rank INTEGER NOT NULL, event_id TEXT NOT NULL, body TEXT NOT NULL,
    turn_id TEXT);
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765000800000,"manual_id":null}',0,'00000000-0000-7000-8000-000000000006','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765000800000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"requested","at_ms":1765020000000,"host":"aaaa0000"}',NULL);
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765004400000,"manual_id":null}',1,'00000000-0000-7000-8000-000000000007','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765004400000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"skipped","at_ms":1765020000000,"host":"aaaa0000"}',NULL);
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765008000000,"manual_id":null}',3,'00000000-0000-7000-8000-000000000009','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765008000000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"interrupted","at_ms":1765020000001,"host":"aaaa0000"}',NULL);
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765011600000,"manual_id":null}',4,'00000000-0000-7000-8000-000000000011','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765011600000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":{"failed":{"error":"boom"}},"at_ms":1765020000002,"host":"aaaa0000"}',NULL);
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null}',5,'00000000-0000-7000-8000-000000000013','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":{"completed":{"turn_id":"turn-2"}},"at_ms":1765020003000,"host":"aaaa0000"}','turn-2');
INSERT INTO schedule_runs VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765018800000,"manual_id":null}',2,'00000000-0000-7000-8000-000000000014','{"occurrence":{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765018800000,"manual_id":null},"version":"00000000-0000-7000-8000-000000000001","state":"started","at_ms":1765020000000,"host":"aaaa0000"}',NULL);
CREATE TABLE schedule_attempts (
    occurrence TEXT NOT NULL, version TEXT NOT NULL, host TEXT NOT NULL, rank INTEGER NOT NULL,
    PRIMARY KEY (occurrence,version,host));
INSERT INTO schedule_attempts VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765008000000,"manual_id":null}','00000000-0000-7000-8000-000000000001','aaaa0000',3);
INSERT INTO schedule_attempts VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765011600000,"manual_id":null}','00000000-0000-7000-8000-000000000001','aaaa0000',4);
INSERT INTO schedule_attempts VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null}','00000000-0000-7000-8000-000000000001','aaaa0000',5);
INSERT INTO schedule_attempts VALUES('{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765018800000,"manual_id":null}','00000000-0000-7000-8000-000000000001','aaaa0000',2);
CREATE TABLE schedule_results (
    turn_id TEXT PRIMARY KEY, occurrence TEXT NOT NULL);
INSERT INTO schedule_results VALUES('turn-2','{"schedule_id":"00000000-0000-7000-8000-000000000002","due_ms":1765015200000,"manual_id":null}');
CREATE VIEW visible_turns AS
    SELECT t.* FROM turns t WHERE NOT EXISTS (
        SELECT 1 FROM schedule_results sr JOIN schedule_runs r ON r.occurrence=sr.occurrence
        WHERE sr.turn_id=t.id AND r.turn_id IS NOT sr.turn_id);
CREATE INDEX turns_by_conversation ON turns(conversation_id, completed_at_ms, id);
CREATE INDEX requested_schedule_runs ON schedule_runs(occurrence) WHERE rank=0;
COMMIT;
