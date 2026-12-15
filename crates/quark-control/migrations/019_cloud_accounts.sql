-- An org's cloud accounts (Connections): an AWS role in the org's own account
-- that the Quark Cluster's AWS identity may assume, with the org's external id.
-- Quark Cloud keeps no AWS keys; it asks the Quark Cluster's edge to assume the
-- role when a runtime's worker needs credentials, for people allowed to use it.

-- The external id every role of the org's trusts: made once, never shown to
-- anyone outside the org's admins.
CREATE TABLE org_aws (
    org_id      TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    external_id TEXT NOT NULL UNIQUE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE cloud_accounts (
    id          TEXT PRIMARY KEY,
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    provider    TEXT NOT NULL CHECK (provider IN ('aws')),
    name        TEXT NOT NULL,
    account     TEXT NOT NULL, -- the AWS account id, 12 digits
    role_arn    TEXT NOT NULL,
    -- Everyone in the org may use it, or only the people in
    -- cloud_account_people.
    everyone    BOOLEAN NOT NULL DEFAULT true,
    -- working: the role was last assumed; refused: AWS last refused it.
    state       TEXT NOT NULL DEFAULT 'working' CHECK (state IN ('working', 'refused')),
    checked_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by  TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (org_id, role_arn),
    UNIQUE (org_id, name)
);

CREATE TABLE cloud_account_people (
    account_id TEXT NOT NULL REFERENCES cloud_accounts(id) ON DELETE CASCADE,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (account_id, user_id)
);
