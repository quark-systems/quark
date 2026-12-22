-- The plan to hand work from a Project to another, or to merge it into one
-- (quark#614), kept as project_splits keeps a split. `applied` is what it
-- took (JSON), so a stopped transfer can go on and an applied one can be
-- undone.
CREATE TABLE project_transfers (
    project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    revision    INTEGER NOT NULL,
    state       TEXT NOT NULL,
    spec        TEXT NOT NULL,
    updated_by  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    applied     TEXT
);
