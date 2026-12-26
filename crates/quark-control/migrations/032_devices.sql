-- The phones and tablets a person gets notifications on: one per sign-in, gone
-- with it. A push token lets the holder of this deployment's push key reach the
-- device, so it counts as a secret and is never logged. The public key seals
-- what a notification says; only the device can open it.
CREATE TABLE devices (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- The sign-in it came with (refresh_tokens.family).
    family      TEXT NOT NULL UNIQUE,
    name        TEXT NOT NULL,
    push_token  TEXT NOT NULL UNIQUE,
    -- The token is from a build run from Xcode, which Apple serves apart.
    sandbox     BOOLEAN NOT NULL,
    -- X25519, base64url.
    public_key  TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX devices_user ON devices(user_id);
