-- The Quark projects inside each runtime, as its core last reported them in
-- its heartbeat: what the console lists as Projects. Names and states only,
-- never their contents.
CREATE TABLE runtime_projects (
    data_plane_id TEXT NOT NULL REFERENCES data_planes(id) ON DELETE CASCADE,
    project_id    TEXT NOT NULL,
    name          TEXT NOT NULL,
    status        TEXT NOT NULL,
    repos         INTEGER NOT NULL DEFAULT 0,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (data_plane_id, project_id)
);
