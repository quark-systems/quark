-- One-time agreements an org's admin accepted for an agent, such as IBM Bob's
-- license. Every runtime in the org records them, so no worker stops to ask.
CREATE TABLE org_agent_consents (
    org_id   TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    harness  TEXT NOT NULL,
    consent  TEXT NOT NULL,
    given_by TEXT NOT NULL REFERENCES users(id),
    given_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, harness, consent)
);
