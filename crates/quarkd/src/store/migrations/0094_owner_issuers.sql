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
-- `issuer_subject` is the subject the issuer vouched for, written only
-- by this version (as `user_id` at the time). An older quarkd changing
-- an existing owner updates only user_id, name, email and github, so
-- `issuer_subject` then still names the former owner while `user_id`
-- names the new one: the row is a mixed one, treated as a legacy
-- Quark Cloud owner (empty issuer, empty proof, runs the work) by
-- every reader until `Store::fill_empty_issuers` repairs it at start.
-- A row an older quarkd inserts after a rollback has an empty
-- `issuer_subject` and is covered the same way.
ALTER TABLE project_owners ADD COLUMN issuer_subject TEXT NOT NULL DEFAULT '';
-- Existing rows are Quark Cloud owners who ran their work: proof,
-- runs_work and issuer_subject are set for them here. An older quarkd
-- writing after a rollback leaves proof empty and runs_work 0 (the
-- defaults); those rows are repaired at start by
-- `Store::fill_empty_issuers`, which also fills their issuer.
UPDATE project_owners SET proof = 'quark_cloud', runs_work = 1, issuer_subject = user_id;

-- Whose sign-in an account is: keep the issuer that vouched for them,
-- like project_owners. Empty means this Quark's own Quark Cloud.
-- `issuer_subject` works the same way: only this version writes it,
-- and a row where it differs from `user_id` (or is empty) is a mixed
-- or rollback row, treated as a legacy Quark Cloud owner until the
-- start step repairs it.
ALTER TABLE account_owners ADD COLUMN issuer TEXT NOT NULL DEFAULT '';
ALTER TABLE account_owners ADD COLUMN issuer_subject TEXT NOT NULL DEFAULT '';
UPDATE account_owners SET issuer_subject = user_id;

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
