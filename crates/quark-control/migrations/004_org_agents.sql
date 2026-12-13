-- The agents an org provides to its members (spec K19): which kinds, never
-- the keys. The Quark Cluster keeps each key at its edge and adds it to the
-- org's Clusters' requests, so it is in neither a Cluster nor Quark Cloud.
CREATE TABLE org_agents (
    org_id  TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    kind    TEXT NOT NULL,
    hint    TEXT NOT NULL, -- the key's last four characters, to tell keys apart
    set_by  TEXT NOT NULL REFERENCES users(id),
    set_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, kind)
);
