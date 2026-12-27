-- Who changed a secret, when Quark knows the person. Private audit
-- records only: no route, event, export, log line or telemetry reads
-- this table, and no sign-in token is stored in it. Rows survive the
-- deletion of their Project or account, so there are no foreign keys.
-- `person_known` is 1 with the person's issuer, subject, name, email
-- and proof copied in full, or 0 with all of those empty. Provenance
-- is how the call came in (a paired device's id, or unknown), never
-- the person.
CREATE TABLE secret_audit (
    id INTEGER PRIMARY KEY,
    ts TEXT NOT NULL,
    project_id TEXT,
    kind TEXT NOT NULL,
    action TEXT NOT NULL,
    secret_name TEXT NOT NULL,
    person_known INTEGER NOT NULL,
    issuer TEXT,
    subject TEXT,
    name TEXT,
    email TEXT,
    proof TEXT,
    provenance_kind TEXT NOT NULL,
    provenance_id TEXT
);
