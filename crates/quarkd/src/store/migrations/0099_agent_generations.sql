-- One row per agent generation (a coordinator generation, or one
-- generation of a worker, reviewer or verifier), with what started
-- it and who is accountable. Copies of the task's (or Project's)
-- stored snapshots, taken at the launch, so a later change of
-- owner or name does not rewrite them. Additive and nullable like
-- 0097; cascades with the Project. No token, e-mail or personal
-- datum ever reaches the event log, logs or telemetry.
CREATE TABLE IF NOT EXISTS agent_generations (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    task_id TEXT,
    kind TEXT NOT NULL,
    generation TEXT NOT NULL,
    cause TEXT NOT NULL,
    started_by_kind TEXT,
    started_by_ref TEXT,
    started_by_issuer TEXT,
    started_by_subject TEXT,
    started_by_name TEXT,
    started_by_proof TEXT,
    started_by_id TEXT,
    accountable_source TEXT,
    accountable_issuer TEXT,
    accountable_subject TEXT,
    accountable_name TEXT,
    accountable_proof TEXT,
    accountable_id TEXT,
    provenance_device_id TEXT,
    harness TEXT,
    model TEXT,
    started_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS agent_generations_worker_unique
    ON agent_generations (project_id, task_id, generation)
    WHERE task_id IS NOT NULL;

-- A start recorded under an opaque id, to be carried by the
-- launch that follows it. The supervisor carries only the id,
-- without knowing what it means. Starts older than 30 days are deleted.
CREATE TABLE IF NOT EXISTS generation_starts (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    engine_id TEXT NOT NULL,
    cause TEXT NOT NULL,
    started_by_kind TEXT,
    started_by_ref TEXT,
    started_by_issuer TEXT,
    started_by_subject TEXT,
    started_by_name TEXT,
    started_by_proof TEXT,
    started_by_id TEXT,
    accountable_source TEXT,
    accountable_issuer TEXT,
    accountable_subject TEXT,
    accountable_name TEXT,
    accountable_proof TEXT,
    accountable_id TEXT,
    provenance_device_id TEXT,
    created_at TEXT NOT NULL
);

-- A launch held until its task row (or its recorded start)
-- exists: the supervisor's launch can beat the snapshot that
-- first records the task. Held launches older than a day are
-- resolved from their task row when one exists, and dropped
-- when it does not.
CREATE TABLE IF NOT EXISTS pending_agent_generations (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    engine_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    cause TEXT NOT NULL,
    started_by_kind TEXT,
    started_by_ref TEXT,
    started_by_issuer TEXT,
    started_by_subject TEXT,
    started_by_name TEXT,
    started_by_proof TEXT,
    started_by_id TEXT,
    accountable_source TEXT,
    accountable_issuer TEXT,
    accountable_subject TEXT,
    accountable_name TEXT,
    accountable_proof TEXT,
    accountable_id TEXT,
    provenance_device_id TEXT,
    harness TEXT,
    model TEXT,
    catchup INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

-- How far the generation recorder has read the event log, so a
-- restart resumes where it left off: a launch during a restart
-- is recorded once, and launches before the cursor was first
-- set (the log's head at that start) get no row.
CREATE TABLE IF NOT EXISTS agent_generation_cursor (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    seq INTEGER NOT NULL
);

-- The start recorded for a coordinator switch, by the switch id.
CREATE TABLE IF NOT EXISTS coordinator_switch_starts (
    switch_id TEXT PRIMARY KEY REFERENCES coordinator_switches(id) ON DELETE CASCADE,
    start_id TEXT NOT NULL
);
