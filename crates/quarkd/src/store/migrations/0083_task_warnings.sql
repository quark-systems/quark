-- One launch can carry more than one warning (for example OpenCode
-- starting without Quark's tools, plus another launch warning), which
-- the single `warning`/`warning_kind` pair cannot hold. `warnings` is
-- a JSON array of {"reason", "kind"} objects; a task's existing single
-- warning is carried into it, with a missing kind reading as `launch`.

ALTER TABLE tasks ADD COLUMN warnings TEXT;
UPDATE tasks
SET warnings = json_array(json_object('reason', warning, 'kind', COALESCE(warning_kind, 'launch')))
WHERE warning IS NOT NULL;
ALTER TABLE tasks DROP COLUMN warning;
ALTER TABLE tasks DROP COLUMN warning_kind;
