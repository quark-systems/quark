-- Sign-ins and refused attempts (quark-bwf, part 2 of the audit log).
--
-- `count` holds how many attempts one refusal entry stands for: the first
-- refusal of a kind is written at once with count 1, later ones in the
-- hour are counted in memory and written when the hour is over. Other
-- entries leave it null. Additive only, so an older quarkd still opens
-- the database and ignores the column.
ALTER TABLE audit_log ADD COLUMN count INTEGER;
--
-- The last time each way in was seen, so a restart does not write a
-- sign-in for everyone again. Only who (issuer, subject) and the way in
-- (proof) and when: no name, email, token or value. Rows older than 30
-- days are removed when the table is loaded.
CREATE TABLE IF NOT EXISTS audit_last_seen (
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    proof TEXT NOT NULL,
    last_seen TEXT NOT NULL,
    PRIMARY KEY (issuer, subject, proof)
);
CREATE INDEX IF NOT EXISTS audit_last_seen_seen ON audit_last_seen (last_seen);
