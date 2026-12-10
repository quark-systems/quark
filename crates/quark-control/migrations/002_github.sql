-- The GitHub App installation an org's cores take tokens for. Only its id
-- and account name: tokens are minted on demand and never stored.
ALTER TABLE orgs ADD COLUMN github_installation BIGINT;
ALTER TABLE orgs ADD COLUMN github_account TEXT;
-- One installation serves one org.
CREATE UNIQUE INDEX orgs_github_installation ON orgs(github_installation)
    WHERE github_installation IS NOT NULL;
