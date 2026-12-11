-- Where each Project keeps its issues: its Beads database (no row) or one
-- external tracker, with that tracker's settings as JSON.

CREATE TABLE issue_tracking (
    project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    provider    TEXT NOT NULL,
    settings    TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
