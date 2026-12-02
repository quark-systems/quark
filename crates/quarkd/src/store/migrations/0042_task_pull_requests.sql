-- Every pull request a task reported, not only its newest: one task can
-- open several, such as a stack where each one is based on the one below.
-- The PR center tracks each, and the task is done only once all of them
-- landed (or were closed). Rows are kept when the engine later reports
-- another pull request, so none is lost between reads.

CREATE TABLE task_pull_requests (
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    url        TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (task_id, url)
);

INSERT OR IGNORE INTO task_pull_requests (task_id, url, created_at)
    SELECT id, pull_request_url, COALESCE(updated_at, created_at)
    FROM tasks WHERE pull_request_url IS NOT NULL;
