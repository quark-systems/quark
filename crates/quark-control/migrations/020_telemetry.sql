-- An org's telemetry policy for its Quark Cloud projects
-- (docs/configuration/telemetry.md): the level its members start at, the
-- least they may choose (agreeing to it is required to use the org), and the
-- most they may choose. No row: start at usage, nothing required, content
-- allowed.
CREATE TABLE org_telemetry (
    org_id        TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    default_level TEXT NOT NULL CHECK (default_level IN ('off', 'usage', 'content')),
    floor         TEXT NOT NULL CHECK (floor IN ('off', 'usage', 'content')),
    max           TEXT NOT NULL CHECK (max IN ('off', 'usage', 'content')),
    set_by        TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Each member's own level inside the policy (none: the org's default), and
-- the telemetry notice they agreed to: the required level it named, and when.
ALTER TABLE memberships ADD COLUMN telemetry_level TEXT
    CHECK (telemetry_level IN ('off', 'usage', 'content'));
ALTER TABLE memberships ADD COLUMN telemetry_agreed TEXT
    CHECK (telemetry_agreed IN ('off', 'usage', 'content'));
ALTER TABLE memberships ADD COLUMN telemetry_agreed_at TIMESTAMPTZ;
