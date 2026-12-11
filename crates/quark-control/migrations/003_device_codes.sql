-- Device sign-in (RFC 8628): a client that cannot open a browser here (the
-- CLI, an iPhone) shows a short user code; a person already signed in on
-- another client approves it; the new client polls with its long device
-- code and gets a sign-in of its own. Both codes are kept only as hashes.
CREATE TABLE device_codes (
    device_hash  TEXT PRIMARY KEY,
    user_hash    TEXT NOT NULL UNIQUE,
    device       TEXT NOT NULL,
    -- Set when a signed-in person approves.
    user_id      TEXT REFERENCES users(id) ON DELETE CASCADE,
    approved_at  TIMESTAMPTZ,
    expires_at   TIMESTAMPTZ NOT NULL
);
CREATE INDEX device_codes_expiry ON device_codes(expires_at);
