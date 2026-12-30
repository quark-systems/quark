-- How the task's current worker was started with respect to its own
-- process list: a JSON {"state": ..., "reason": ...} object (state
-- "wrapped", "off", "fallback" or "unknown"; reason only for
-- "fallback"). Older rows read as unknown.
ALTER TABLE tasks ADD COLUMN process_only TEXT;
