-- The plan to split a Project into teams where it lives (quark#614). One per
-- Project; `revision` goes up on every change, so an edit made against an
-- older plan is refused.
CREATE TABLE project_splits (
    project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    revision    INTEGER NOT NULL,
    state       TEXT NOT NULL,
    spec        TEXT NOT NULL,
    updated_by  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
