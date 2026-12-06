-- quark#373 follow-up: merge targets became one switch per repo ("merge
-- into any branch") instead of a list of branches. A `*` branch row now
-- means the switch is on; the per-branch rows 0043 allowed are dropped,
-- and the Project's settings start with every repo off.
DELETE FROM merge_targets;
