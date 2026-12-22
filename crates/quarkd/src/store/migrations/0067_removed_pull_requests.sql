-- Pull requests someone took off a task, so an engine snapshot read before
-- the removal cannot put one back.
CREATE TABLE removed_task_pull_requests (
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    url        TEXT NOT NULL,
    removed_at TEXT NOT NULL,
    PRIMARY KEY (task_id, url)
);

-- 1 while the forge says the repository has no pull request with this
-- number; the row's state is then 'closed', so it holds no task up.
ALTER TABLE pull_requests ADD COLUMN missing INTEGER NOT NULL DEFAULT 0;
