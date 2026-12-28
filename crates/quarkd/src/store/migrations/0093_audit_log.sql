-- The one audit log: who did what, and who is accountable. Private
-- audit records only: no route, event, export, log line or telemetry
-- reads this table, and no sign-in token or secret value is stored in
-- it. Rows survive the deletion of their Project or account, so there
-- are no foreign keys.
--
-- `seq` is AUTOINCREMENT: a rolled-back insert rolls the counter back
-- with it, so a hole in `seq` means a row was deleted. `id` is a UUIDv7
-- for new rows. Actor and accountable person use one shape (issuer,
-- subject, name, email, proof); an owner's issuer is null until the
-- owner record carries one. A person with proof `declared` is written
-- as such and is never proven. `accountable_source` is `asked`,
-- `owner`, `not_known`, or `not_recorded` for rows taken over from
-- `secret_audit`, whose accountable person was never recorded.
CREATE TABLE audit_log (
    format_version INTEGER NOT NULL,
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    ts TEXT NOT NULL,
    project_id TEXT,
    action TEXT NOT NULL,
    result TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_issuer TEXT,
    actor_subject TEXT,
    actor_name TEXT,
    actor_email TEXT,
    actor_proof TEXT,
    actor_device_id TEXT,
    actor_id TEXT,
    accountable_issuer TEXT,
    accountable_subject TEXT,
    accountable_name TEXT,
    accountable_email TEXT,
    accountable_proof TEXT,
    accountable_source TEXT NOT NULL
);
CREATE INDEX audit_log_ts ON audit_log (ts);
CREATE INDEX audit_log_project ON audit_log (project_id);
CREATE INDEX audit_log_action ON audit_log (action);

-- Take over `secret_audit` without losing a row. The old table stays
-- in place, with no new writes; deletion by age must cover both.
INSERT INTO audit_log
    (format_version, id, ts, project_id, action, result, target_kind, target_id,
     actor_kind, actor_issuer, actor_subject, actor_name, actor_email, actor_proof,
     actor_device_id, actor_id, accountable_issuer, accountable_subject,
     accountable_name, accountable_email, accountable_proof, accountable_source)
SELECT
    1,
    printf('backfill-%d', id),
    ts,
    project_id,
    CASE kind
        WHEN 'project_secret' THEN 'secret'
        WHEN 'project_credential' THEN 'credential'
        ELSE kind
    END || '.' || CASE action
        WHEN 'created' THEN 'create'
        WHEN 'replaced' THEN 'replace'
        WHEN 'changed' THEN 'change'
        WHEN 'hosts_changed' THEN 'change_hosts'
        WHEN 'set' THEN 'set'
        WHEN 'deleted' THEN 'delete'
        WHEN 'delete_failed' THEN 'delete'
        WHEN 'delete_requested' THEN 'delete'
        ELSE action
    END,
    CASE action
        WHEN 'delete_failed' THEN 'failed'
        WHEN 'delete_requested' THEN 'requested'
        ELSE 'done'
    END,
    kind,
    secret_name,
    CASE
        WHEN person_known = 1 THEN 'person'
        WHEN provenance_kind = 'device' THEN 'device'
        ELSE 'unknown'
    END,
    CASE WHEN person_known = 1 THEN issuer END,
    CASE WHEN person_known = 1 THEN subject END,
    CASE WHEN person_known = 1 THEN name END,
    CASE WHEN person_known = 1 THEN email END,
    CASE WHEN person_known = 1 THEN proof END,
    CASE WHEN provenance_kind = 'device' THEN provenance_id END,
    NULL,
    NULL, NULL, NULL, NULL, NULL,
    'not_recorded'
FROM secret_audit
ORDER BY id;
