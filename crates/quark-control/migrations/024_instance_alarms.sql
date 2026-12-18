-- Instance admins may snooze a fleet alarm (/v1/instance/alarms): it stays
-- listed but stops counting until `until`. Keyed by the alarm's stable id.
CREATE TABLE instance_alarm_snoozes (
    alarm      TEXT PRIMARY KEY,
    until      TIMESTAMPTZ NOT NULL,
    by_user    TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The fleet's alarms as last worked out: when each was first and last seen,
-- and when it cleared, so a lasting one can escalate after its deadline and a
-- cleared one shows as Repaired for a day. `alarm` is what was shown.
CREATE TABLE instance_alarms (
    id          TEXT PRIMARY KEY,
    first_seen  TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen   TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at TIMESTAMPTZ,
    alarm       JSONB NOT NULL
);
