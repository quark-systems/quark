-- iPhones and iPads this quarkd notifies itself, with its own push key
-- (docs/engine/push.md). A push token is a secret: never log it.
CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    -- X25519, base64url: what is sent is sealed to it.
    public_key TEXT NOT NULL UNIQUE,
    push_token TEXT NOT NULL,
    sandbox INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL DEFAULT '',
    registered_at TEXT NOT NULL,
    seen_at TEXT NOT NULL
);
