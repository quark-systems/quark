-- Where a Project moved to (quark#614). While `returned_at` is NULL the
-- Project is frozen here: archived, its coordinator stopped, and it cannot
-- be unarchived except by undoing the move. `generation` counts moves, so
-- an old copy can tell it was fenced.
CREATE TABLE project_moves (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    moved_to TEXT NOT NULL,
    moved_at TEXT NOT NULL,
    generation INTEGER NOT NULL,
    returned_at TEXT
);
