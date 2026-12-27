-- Devices that signed in to this quarkd's hosted listener with a code
-- (crate::pairing), and the codes waiting to be used. Tokens and codes are
-- kept only as SHA-256 hashes.
CREATE TABLE paired_devices (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    kind         TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    paired_at    TEXT NOT NULL,
    last_seen_at TEXT NOT NULL
);
CREATE TABLE pairing_codes (
    code_hash  TEXT PRIMARY KEY,
    expires_at TEXT NOT NULL
);
