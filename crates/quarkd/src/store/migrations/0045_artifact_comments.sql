-- Comments on library artifacts. They live only in quark.db (the Project
-- repo keeps the artifacts themselves): a comment is a conversation about
-- a version, not part of it.

CREATE TABLE artifact_comments (
    id             TEXT PRIMARY KEY,
    project_id     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    artifact_id    TEXT NOT NULL,
    version        INTEGER NOT NULL,
    anchor_quote   TEXT,
    anchor_prefix  TEXT,
    anchor_suffix  TEXT,
    body           TEXT NOT NULL,
    author         TEXT NOT NULL,
    state          TEXT NOT NULL DEFAULT 'open',
    sent_to        TEXT,
    sent_at        TEXT,
    resolved_by    TEXT,
    resolve_note   TEXT,
    resolved_at    TEXT,
    created_at     TEXT NOT NULL
);

CREATE INDEX artifact_comments_by_artifact ON artifact_comments (artifact_id, created_at);
