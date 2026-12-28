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

-- `owner.change` entries in `audit_log` (migration 0093) carry who
-- the target was tied to before and after: the six columns below,
-- filled only for `owner.change` and null for everything else. No
-- names, no emails; a person whose issuer is not known keeps a null
-- issuer, never a guess. Adding nullable columns does not raise
-- `format_version`.
ALTER TABLE audit_log ADD COLUMN before_issuer TEXT;
ALTER TABLE audit_log ADD COLUMN before_subject TEXT;
ALTER TABLE audit_log ADD COLUMN before_proof TEXT;
ALTER TABLE audit_log ADD COLUMN after_issuer TEXT;
ALTER TABLE audit_log ADD COLUMN after_subject TEXT;
ALTER TABLE audit_log ADD COLUMN after_proof TEXT;
