-- Merges the PR center has told the engine of, per pull request and task,
-- so a restart does not tell them again. `landed` distinguishes the first
-- telling from the one once the rest of the task's pull requests are out
-- of the way. Pull requests already merged when this migration ran merged
-- before the hold rules existed, so they are marked `pre_feature_merged`
-- and are told, when they are told at all, with no leftovers named.
-- Seed `landed = 0` for every task pair, which stops the false report
-- while the task is still open; seed `landed = 1` only for tasks that
-- are finished, so a running task whose only pull request merged before
-- the upgrade is still told once, when it lands.
ALTER TABLE pull_requests ADD COLUMN pre_feature_merged INTEGER NOT NULL DEFAULT 0;
UPDATE pull_requests SET pre_feature_merged = 1 WHERE state = 'merged';
CREATE TABLE merge_tells (
    pull_request_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    landed INTEGER NOT NULL,
    told_at TEXT NOT NULL,
    PRIMARY KEY (pull_request_id, task_id, landed)
);
INSERT OR IGNORE INTO merge_tells (pull_request_id, task_id, landed, told_at)
SELECT pr.id, pr.task_id, 0, COALESCE(pr.merged_at, pr.created_at)
FROM pull_requests pr
WHERE pr.task_id IS NOT NULL AND pr.state = 'merged';
INSERT OR IGNORE INTO merge_tells (pull_request_id, task_id, landed, told_at)
SELECT pr.id, tp.task_id, 0, COALESCE(pr.merged_at, pr.created_at)
FROM pull_requests pr
JOIN task_pull_requests tp ON tp.url = pr.url
WHERE pr.state = 'merged' AND (pr.task_id IS NULL OR tp.task_id <> pr.task_id);
INSERT OR IGNORE INTO merge_tells (pull_request_id, task_id, landed, told_at)
SELECT pr.id, pr.task_id, 1, COALESCE(pr.merged_at, pr.created_at)
FROM pull_requests pr JOIN tasks t ON t.id = pr.task_id
WHERE pr.state = 'merged' AND t.state IN ('done', 'failed', 'cancelled');
INSERT OR IGNORE INTO merge_tells (pull_request_id, task_id, landed, told_at)
SELECT pr.id, tp.task_id, 1, COALESCE(pr.merged_at, pr.created_at)
FROM pull_requests pr
JOIN task_pull_requests tp ON tp.url = pr.url
JOIN tasks t ON t.id = tp.task_id
WHERE pr.state = 'merged' AND (pr.task_id IS NULL OR tp.task_id <> pr.task_id)
  AND t.state IN ('done', 'failed', 'cancelled');
