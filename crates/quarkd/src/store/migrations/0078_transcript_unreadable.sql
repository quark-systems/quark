-- Whether Quark could not read the source's conversation when it last tried
-- (OpenCode's database missing, locked or changed), so the app says so
-- instead of showing an empty transcript.

ALTER TABLE transcript_index ADD COLUMN unreadable INTEGER NOT NULL DEFAULT 0;
