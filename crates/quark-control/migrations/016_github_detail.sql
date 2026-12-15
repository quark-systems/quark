-- Who linked the org's GitHub installation, when, and whether it is on a
-- person's account or a GitHub organization (`User` or `Organization`).
ALTER TABLE orgs
    ADD COLUMN github_account_kind TEXT,
    ADD COLUMN github_linked_by    TEXT REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN github_linked_at    TIMESTAMPTZ;
