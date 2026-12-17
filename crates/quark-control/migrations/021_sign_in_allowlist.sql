-- Who may sign in to a Quark Cloud whose sign-in is limited to an allowlist
-- (QUARK_CONTROL_SIGN_IN=allowlist): GitHub accounts by their numeric id,
-- which a rename can't change. Its deployment admins add people; a pending
-- invitation that names someone's login adds them when they sign in.
CREATE TABLE sign_in_allowlist (
    github_id   TEXT PRIMARY KEY,
    login       TEXT,
    via         TEXT NOT NULL CHECK (via IN ('admin', 'invitation')),
    added_by    TEXT REFERENCES users(id) ON DELETE SET NULL,
    added_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
