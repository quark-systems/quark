-- Side chats: second conversations with a Project's coordinator that never
-- enter the main one. Each runs as its own harness session (`session_ref`
-- is the harness's id for it); its hand-offs are briefs, never the
-- transcript.

CREATE TABLE side_chats (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title         TEXT NOT NULL,
    anchor_kind   TEXT,
    anchor_id     TEXT,
    anchor_title  TEXT,
    state         TEXT NOT NULL DEFAULT 'idle',
    harness       TEXT,
    model         TEXT,
    session_ref   TEXT,
    error         TEXT,
    last_line     TEXT,
    archived      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);

CREATE INDEX side_chats_by_project ON side_chats (project_id, updated_at);

CREATE TABLE side_chat_messages (
    id          TEXT PRIMARY KEY,
    chat_id     TEXT NOT NULL REFERENCES side_chats(id) ON DELETE CASCADE,
    role        TEXT NOT NULL,
    text        TEXT NOT NULL,
    -- JSON: {"sources": [...], "follow_ups": [...], "suggestions": [...]}
    extra       TEXT,
    brief_id    TEXT,
    created_at  TEXT NOT NULL
);

CREATE INDEX side_chat_messages_by_chat ON side_chat_messages (chat_id, created_at);

CREATE TABLE side_chat_briefs (
    id           TEXT PRIMARY KEY,
    chat_id      TEXT NOT NULL REFERENCES side_chats(id) ON DELETE CASCADE,
    project_id   TEXT NOT NULL,
    intent       TEXT NOT NULL,
    ask          TEXT NOT NULL,
    -- JSON: {"because": [...], "still_open": [...], "options": [...], "sources": [...]}
    body         TEXT NOT NULL,
    state        TEXT NOT NULL DEFAULT 'draft',
    is_update    INTEGER NOT NULL DEFAULT 0,
    outbox_id    TEXT,
    decision_id  TEXT,
    error        TEXT,
    sent_at      TEXT,
    created_at   TEXT NOT NULL
);

CREATE INDEX side_chat_briefs_by_chat ON side_chat_briefs (chat_id, created_at);
