-- How an org's runtimes move to a new Quark Cloud release (src/updates.rs):
-- `manual` (someone presses Upgrade), `asleep` (Quark Cloud upgrades a
-- runtime while it sleeps, so it wakes on the new release) or `weekly`
-- (Quark Cloud upgrades every runtime in a weekly window: `day` 0 = Sunday,
-- `hour` 0-23, both UTC). No row: manual.
CREATE TABLE org_updates (
    org_id   TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    mode     TEXT NOT NULL CHECK (mode IN ('manual', 'asleep', 'weekly')),
    day      SMALLINT NOT NULL DEFAULT 0 CHECK (day BETWEEN 0 AND 6),
    hour     SMALLINT NOT NULL DEFAULT 3 CHECK (hour BETWEEN 0 AND 23),
    set_by   TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
