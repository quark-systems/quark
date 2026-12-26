-- A non-fatal launch warning for the task's current worker, such as a
-- harness that may stop to ask before work outside its worktree, or a
-- prepare being retried; NULL while the launch had none.

ALTER TABLE tasks ADD COLUMN warning TEXT;
