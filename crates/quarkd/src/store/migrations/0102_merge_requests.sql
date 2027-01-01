-- Pull requests the user asked the coordinator to merge. The PR center
-- merges each through the guarded merge once it is ready, on the head the
-- user asked for or the same change brought up to date by Quark. `ask_id`
-- is the user's own message or answered decision the ask was checked
-- against, and `said` the words quoted from it. `active` is 0 once the
-- request ended (merged, refused, changed or cancelled); the row stays, so
-- the same ask is not used again for a different change, except one that
-- resolves a conflict. `cancelled` is 1 when the user took the ask back.
CREATE TABLE pr_merge_requests (
    pull_request_id TEXT PRIMARY KEY REFERENCES pull_requests(id) ON DELETE CASCADE,
    head_sha TEXT NOT NULL,
    patch_id TEXT,
    ask_id TEXT NOT NULL,
    said TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    cancelled INTEGER NOT NULL DEFAULT 0,
    requested_at TEXT NOT NULL
);

-- The newest head whose conflict with its base the pull request's worker was
-- asked to resolve, so a refused merge asks once per head.
CREATE TABLE pr_conflict_tells (
    pull_request_id TEXT PRIMARY KEY REFERENCES pull_requests(id) ON DELETE CASCADE,
    head_sha TEXT NOT NULL
);
