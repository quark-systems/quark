-- Which agents an org allows and how its people may sign in to each
-- (subscription, their own API key). Every developer signs in as themselves;
-- the org never holds a credential here. No row: allowed, either way.
CREATE TABLE org_agent_policies (
    org_id       TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    harness      TEXT NOT NULL,
    allowed      BOOLEAN NOT NULL,
    subscription BOOLEAN NOT NULL,
    api_key      BOOLEAN NOT NULL,
    set_by       TEXT REFERENCES users(id) ON DELETE SET NULL,
    set_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, harness)
);
