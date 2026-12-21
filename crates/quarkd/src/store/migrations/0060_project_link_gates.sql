-- Cross-Project issue links (quark#614, Phase 3): the Beads gate that
-- holds the waiting issue out of `bd ready` (built-in issues only), and
-- when the blocker closed and the link was resolved.
ALTER TABLE project_links ADD COLUMN gate_id TEXT;
ALTER TABLE project_links ADD COLUMN resolved_at TEXT;
