-- A decision's record in the Project's external tracker, when its issue
-- tracking records decisions there: the tracker's issue id, and whether
-- it was closed with the answer.

CREATE TABLE decision_records (
    decision_id TEXT PRIMARY KEY REFERENCES decisions(id) ON DELETE CASCADE,
    project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    issue_id    TEXT NOT NULL,
    closed      INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);
