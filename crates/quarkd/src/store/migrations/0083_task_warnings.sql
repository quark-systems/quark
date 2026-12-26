-- One launch can carry more than one warning (for example OpenCode
-- starting without Quark's tools, plus another launch warning), which
-- the single `warning`/`warning_kind` pair cannot hold. `warnings` is
-- a JSON array of {"reason", "kind"} objects.
--
-- The old columns are kept, not dropped: this migration is `additive`,
-- and the quarkd before it selects both columns for every task. The
-- stored warning is copied into `warnings` (a missing kind reads as
-- `launch`), then both old columns are set to NULL so an older build
-- shows no stale warning. They are unused from here on.

ALTER TABLE tasks ADD COLUMN warnings TEXT;
UPDATE tasks
SET warnings = json_array(json_object('reason', warning, 'kind', COALESCE(warning_kind, 'launch')))
WHERE warning IS NOT NULL;
UPDATE tasks SET warning = NULL, warning_kind = NULL;
