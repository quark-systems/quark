-- The index of each Project's library (artifacts and their versions). The
-- Project repo's `library/` is the source of truth: quarkd rebuilds these
-- rows from it at start (`crate::artifacts::reindex`), keeping `pinned` and
-- `archived_at`, which live only here.
-- `task_event_id` is the status line (`artifact [path=...]: ...`) a version
-- was published from, so a line publishes once.

CREATE TABLE artifacts (
    id              TEXT PRIMARY KEY,
    project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug            TEXT NOT NULL,
    title           TEXT NOT NULL,
    kind            TEXT NOT NULL,
    summary         TEXT,
    created_by      TEXT NOT NULL,
    task_id         TEXT,
    current_version INTEGER NOT NULL,
    pinned          INTEGER NOT NULL DEFAULT 0,
    archived_at     TEXT,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (project_id, slug)
);

CREATE TABLE artifact_versions (
    artifact_id   TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
    n             INTEGER NOT NULL,
    path          TEXT NOT NULL,
    bytes         INTEGER NOT NULL,
    sha256        TEXT NOT NULL,
    mime          TEXT NOT NULL,
    note          TEXT,
    created_by    TEXT NOT NULL,
    commit_sha    TEXT,
    lfs           INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    task_event_id INTEGER UNIQUE,
    PRIMARY KEY (artifact_id, n)
);

-- Status lines that asked for an artifact quarkd could not publish (a
-- missing file, a path outside the worktree), so they are not retried.
CREATE TABLE artifact_refusals (
    task_event_id INTEGER PRIMARY KEY,
    reason        TEXT NOT NULL
);
