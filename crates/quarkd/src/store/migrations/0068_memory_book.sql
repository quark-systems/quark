-- What Quark knows about each Beads memory that Beads has no place for:
-- what kind it is, its topic, when it was true, what replaced it and how
-- often sessions read it. Beads keeps the text of a memory in force; an
-- archived one is gone from Beads and its text is here. `used_in` is a JSON
-- list of the tasks that read it. `embedding` is little-endian f32s from
-- `embedding_model`, when the machine has one.

CREATE TABLE memory_book (
    project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    key             TEXT NOT NULL,
    text            TEXT NOT NULL,
    kind            TEXT NOT NULL,
    -- 1 when a person set the kind, so nothing changes it for them.
    kind_set        INTEGER NOT NULL DEFAULT 0,
    topic           TEXT,
    valid_from      TEXT NOT NULL,
    valid_to        TEXT,
    -- superseded, merged, expired, moved_to_docs or forgotten, once archived.
    archived_as     TEXT,
    superseded_by   TEXT,
    verified_at     TEXT,
    reads           INTEGER NOT NULL DEFAULT 0,
    last_read       TEXT,
    used_in         TEXT NOT NULL DEFAULT '[]',
    embedding       BLOB,
    embedding_model TEXT,
    PRIMARY KEY (project_id, key)
);

-- The memories an accepted proposal replaces, as a JSON list of keys.
ALTER TABLE memory_proposals ADD COLUMN replaces TEXT;
