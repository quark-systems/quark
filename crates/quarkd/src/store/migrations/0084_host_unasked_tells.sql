-- Pull requests whose worker host could not be asked about unpushed
-- commits at an automatic merge, told to the coordinator once, so a
-- restart does not tell them again. Kept apart from `merge_tells`,
-- which records merges told to the engine: a host-unasked telling is
-- a `merge_held` wake, not a merge telling.
CREATE TABLE host_unasked_tells (
    pull_request_id TEXT PRIMARY KEY,
    told_at TEXT NOT NULL
);
