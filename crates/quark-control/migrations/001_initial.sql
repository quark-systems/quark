-- The control plane's metadata: people, orgs, roles, data planes and
-- sign-in state. No code, transcripts, secrets or task state of any
-- tenant ever lands here (docs/engine/remote-auth.md).

CREATE TABLE users (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    login       TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per way a person signs in: (github, <numeric id>), (w3id, <sub>).
CREATE TABLE identities (
    provider    TEXT NOT NULL,
    subject     TEXT NOT NULL,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    login       TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, subject)
);

CREATE TABLE orgs (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE memberships (
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role        TEXT NOT NULL CHECK (role IN ('viewer', 'member', 'admin')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, user_id)
);
CREATE INDEX memberships_user ON memberships(user_id);

-- An invitation is a one-time code, kept only as its hash.
CREATE TABLE invitations (
    id          TEXT PRIMARY KEY,
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    role        TEXT NOT NULL CHECK (role IN ('viewer', 'member', 'admin')),
    -- When set, only the person with this GitHub login may accept.
    login       TEXT,
    code_hash   TEXT NOT NULL UNIQUE,
    created_by  TEXT NOT NULL REFERENCES users(id),
    expires_at  TIMESTAMPTZ NOT NULL,
    accepted_by TEXT REFERENCES users(id),
    accepted_at TIMESTAMPTZ
);

CREATE TABLE data_planes (
    id                  TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    region              TEXT NOT NULL,
    -- pending: made, core not registered yet; active; deleted.
    status              TEXT NOT NULL CHECK (status IN ('pending', 'active', 'deleted')),
    -- Spent on registration.
    registration_hash   TEXT,
    -- The core's public signing keys, set on registration.
    jwks                JSONB,
    address             TEXT,
    version             TEXT,
    epoch               BIGINT,
    nodes               INTEGER,
    last_seen           TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX data_planes_org ON data_planes(org_id);

-- Between the redirect to an identity provider and its callback.
CREATE TABLE login_states (
    state_hash      TEXT PRIMARY KEY,
    provider        TEXT NOT NULL,
    redirect_uri    TEXT NOT NULL,
    app_state       TEXT,
    code_challenge  TEXT NOT NULL,
    device          TEXT NOT NULL,
    expires_at      TIMESTAMPTZ NOT NULL
);

-- Between the callback and the app trading its one-time code.
CREATE TABLE login_codes (
    code_hash       TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_challenge  TEXT NOT NULL,
    device          TEXT NOT NULL,
    expires_at      TIMESTAMPTZ NOT NULL
);

-- Refresh tokens rotate on every use. A family is every token descended
-- from one sign-in; reusing a spent token revokes the whole family.
CREATE TABLE refresh_tokens (
    token_hash  TEXT PRIMARY KEY,
    family      TEXT NOT NULL,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device      TEXT NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL,
    spent_at    TIMESTAMPTZ,
    revoked_at  TIMESTAMPTZ,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX refresh_tokens_family ON refresh_tokens(family);
