-- The Beads issue a task works on, from start_task's `issue`. Quark claims
-- the issue once the task runs, closes it when the task's work lands, and
-- opens it again when the task is cancelled. `state` is linked, claimed,
-- closed or released.

CREATE TABLE task_issues (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    engine_id  TEXT NOT NULL,
    issue_id   TEXT NOT NULL,
    state      TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, engine_id)
);
