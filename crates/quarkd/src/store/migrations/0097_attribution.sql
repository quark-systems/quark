-- Who started a Project, task or agent generation, and who is
-- accountable for it (quark-oh2). Snapshots, not live references: a
-- later change of owner or of a person's name does not rewrite them.
-- Null means not known, including everything recorded before this
-- migration; it is never filled in from the current owner. No token
-- or gateway note is stored: issuer, subject, name and proof
-- only. No email is asked for or kept in a column of its own,
-- though with some providers the stored subject can be an email
-- address, which is why it never reaches the API.
-- All columns are nullable and additive, so an older quarkd opens a
-- database with them applied and simply does not write them.

-- Projects: what started the Project (its coordinator's first
-- generation) and who was accountable at creation.
ALTER TABLE projects ADD COLUMN started_by_kind TEXT;
ALTER TABLE projects ADD COLUMN started_by_ref TEXT;
ALTER TABLE projects ADD COLUMN started_by_issuer TEXT;
ALTER TABLE projects ADD COLUMN started_by_subject TEXT;
ALTER TABLE projects ADD COLUMN started_by_name TEXT;
ALTER TABLE projects ADD COLUMN started_by_proof TEXT;
ALTER TABLE projects ADD COLUMN accountable_source TEXT;
ALTER TABLE projects ADD COLUMN accountable_issuer TEXT;
ALTER TABLE projects ADD COLUMN accountable_subject TEXT;
ALTER TABLE projects ADD COLUMN accountable_name TEXT;
ALTER TABLE projects ADD COLUMN accountable_proof TEXT;
ALTER TABLE projects ADD COLUMN provenance_device_id TEXT;

-- Tasks: set once at first start, never rewritten by a relaunch,
-- wake, recovery or account switch.
ALTER TABLE tasks ADD COLUMN started_by_kind TEXT;
ALTER TABLE tasks ADD COLUMN started_by_ref TEXT;
ALTER TABLE tasks ADD COLUMN started_by_issuer TEXT;
ALTER TABLE tasks ADD COLUMN started_by_subject TEXT;
ALTER TABLE tasks ADD COLUMN started_by_name TEXT;
ALTER TABLE tasks ADD COLUMN started_by_proof TEXT;
ALTER TABLE tasks ADD COLUMN accountable_source TEXT;
ALTER TABLE tasks ADD COLUMN accountable_issuer TEXT;
ALTER TABLE tasks ADD COLUMN accountable_subject TEXT;
ALTER TABLE tasks ADD COLUMN accountable_name TEXT;
ALTER TABLE tasks ADD COLUMN accountable_proof TEXT;
ALTER TABLE tasks ADD COLUMN provenance_device_id TEXT;

-- Starts the engine has accepted but the task row has not been
-- snapshotted into yet: apply_snapshot applies and deletes the row.
-- One pending start per (project, engine task).
CREATE TABLE IF NOT EXISTS pending_task_attribution (
    project_id TEXT NOT NULL,
    engine_id TEXT NOT NULL,
    started_by_kind TEXT,
    started_by_ref TEXT,
    started_by_issuer TEXT,
    started_by_subject TEXT,
    started_by_name TEXT,
    started_by_proof TEXT,
    accountable_source TEXT,
    accountable_issuer TEXT,
    accountable_subject TEXT,
    accountable_name TEXT,
    accountable_proof TEXT,
    provenance_device_id TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, engine_id),
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);

-- Opaque person ids: `started_by_id` / `accountable_id` are an HMAC
-- over issuer and subject (each with its length in front) under a
-- random key made once and kept here. The key never leaves the
-- database; the id is computed when a start is recorded and stored
-- beside the snapshot, so reading a row needs no key. The issuer
-- and subject stay in their own columns, never in the API.
CREATE TABLE IF NOT EXISTS attribution_key (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    key BLOB NOT NULL
);
ALTER TABLE projects ADD COLUMN started_by_id TEXT;
ALTER TABLE projects ADD COLUMN accountable_id TEXT;
ALTER TABLE tasks ADD COLUMN started_by_id TEXT;
ALTER TABLE tasks ADD COLUMN accountable_id TEXT;
ALTER TABLE pending_task_attribution ADD COLUMN started_by_id TEXT;
ALTER TABLE pending_task_attribution ADD COLUMN accountable_id TEXT;

-- The one declared person for a Quark without sign-in: stored whole,
-- never rebuilt from the instance_id file. Subject is a random id
-- made once; name stays empty. A paired device id is kept
-- beside the person (on the start rows), never as the subject.
CREATE TABLE IF NOT EXISTS declared_person (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    created_at TEXT NOT NULL
);
