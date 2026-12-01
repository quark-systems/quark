-- Credentials kept for an account or a Project. The secret itself is in
-- the macOS Keychain; a row says only that one is kept, its last few
-- characters, and when it was set.

CREATE TABLE credentials (
    scope TEXT NOT NULL,   -- 'account' or 'project'
    owner TEXT NOT NULL,   -- the account id or Project id
    kind TEXT NOT NULL,    -- 'host-token', 'github-token'
    hint TEXT NOT NULL,
    set_at TEXT NOT NULL,
    PRIMARY KEY (scope, owner, kind)
);
