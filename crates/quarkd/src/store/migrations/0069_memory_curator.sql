-- The curator that keeps a Project's memory tidy: its settings and charter,
-- one row per Project, and what it proposes. It changes nothing itself
-- unless `auto_archive` is on, and an archived memory can be put back.

CREATE TABLE memory_curator (
    project_id    TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    enabled       INTEGER NOT NULL DEFAULT 1,
    auto_archive  INTEGER NOT NULL DEFAULT 0,
    -- What every session of the Project is told first; Markdown.
    charter       TEXT,
    charter_at    TEXT,
    charter_by    TEXT,
    last_run      TEXT,
    -- What the last run did, in a sentence.
    last_note     TEXT,
    -- The memories the last run looked at, so an unchanged set is not
    -- looked at again every night.
    last_seen     TEXT
);

CREATE TABLE memory_curation (
    id          TEXT PRIMARY KEY,
    project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    -- supersede, merge, expire, verify, graduate or charter.
    action      TEXT NOT NULL,
    -- JSON list of the memories it is about.
    keys        TEXT NOT NULL,
    -- The memory that stays, for supersede and merge.
    keep        TEXT,
    text        TEXT,
    why         TEXT NOT NULL,
    -- proposed, accepted, declined or lapsed (a later run took its place).
    state       TEXT NOT NULL DEFAULT 'proposed',
    created_at  TEXT NOT NULL,
    decided_at  TEXT,
    decided_by  TEXT
);
CREATE INDEX memory_curation_project ON memory_curation (project_id, state);
