-- Keep who vouched for an owner, not just their id: `user_id` holds the
-- issuer's subject, and `issuer` the issuer that vouched for them. An
-- empty issuer means this Quark's own Quark Cloud and nothing else; it is
-- filled in at start from the configured control plane (see
-- `Store::fill_empty_issuers`). `proof` is how the owner was verified
-- (`quark_cloud`, `oidc`, `gateway`, `declared`); an empty proof marks a
-- row an older quarkd wrote after a rollback, which compares `user_id`
-- alone only while one Quark has one sign-in service, and is treated as
-- legacy Quark Cloud by the comparison in `person::records_match`.
-- `contact_email` is the owner's contact address, kept apart from
-- `email`, which stays the GitHub commit address (empty when the owner
-- is not from GitHub). `runs_work` says the owner also runs the work:
-- their agent sign-ins run it and its commits carry them. The database
-- default is false; existing rows were Quark Cloud owners who ran their
-- work, so they are set to true here. A change of owner sets it again
-- for the new person and never carries it over.
ALTER TABLE project_owners ADD COLUMN issuer TEXT NOT NULL DEFAULT '';
ALTER TABLE project_owners ADD COLUMN proof TEXT NOT NULL DEFAULT '';
ALTER TABLE project_owners ADD COLUMN contact_email TEXT NOT NULL DEFAULT '';
ALTER TABLE project_owners ADD COLUMN runs_work INTEGER NOT NULL DEFAULT 0;
-- Existing rows are Quark Cloud owners who ran their work: proof and
-- runs_work are set for them here. An older quarkd writing after a
-- rollback leaves proof empty and runs_work 0 (the defaults); those
-- rows are repaired at start by `Store::fill_empty_issuers`, which
-- also fills their issuer. An older quarkd changing an existing owner
-- updates only user_id, name, email and github, leaving the new
-- columns of the former owner behind: the row then still names the
-- former owner by issuer, proof and runs_work until the new quarkd
-- rewrites it, so comparisons must not trust those columns alone
-- against a changed user_id.
UPDATE project_owners SET proof = 'quark_cloud', runs_work = 1;

-- Whose sign-in an account is: keep the issuer that vouched for them,
-- like project_owners. Empty means this Quark's own Quark Cloud.
ALTER TABLE account_owners ADD COLUMN issuer TEXT NOT NULL DEFAULT '';

-- Private record of every change of a Project's owner: who it was
-- before and after, who made the change if known, and when. Like
-- secret_audit, nothing reads this table: no route, event, export, log
-- line or telemetry. It holds issuers, subjects and proofs only, never
-- names or emails. Rows survive deletion of the Project (no foreign
-- key).
CREATE TABLE project_owner_audit (
    id INTEGER PRIMARY KEY,
    ts TEXT NOT NULL,
    project_id TEXT NOT NULL,
    before_issuer TEXT,
    before_subject TEXT,
    before_proof TEXT,
    after_issuer TEXT NOT NULL,
    after_subject TEXT NOT NULL,
    after_proof TEXT NOT NULL,
    after_runs_work INTEGER NOT NULL,
    changed_by_issuer TEXT,
    changed_by_subject TEXT,
    changed_by_proof TEXT
);
