# Audit log

`crates/quarkd/src/store/audit.rs` (writer) and
`crates/quarkd/src/api/audit.rs` (`AuditCall`, for the API). One table,
`audit_log` in `quark.db`, migration `0093_audit_log`; sign-ins and
refused attempts add `count` and the `audit_last_seen` table in
migration `0095_audit_signin`. Nothing reads it yet: no route, no event, no export, no
log line, no telemetry. The writer writes only; reading comes once who
may read it is decided.

> An audit log kept only inside Quark helps trace work, but it is
> **not tamper-proof**: agents run as the same user on the machine and
> can rewrite `quark.db`. Only an outside copy, kept elsewhere, changes
> that. The outside copy is out of scope for this log; it resumes from
> `seq` (below) and is where tamper evidence belongs.

## The entry

One row per important action, in a form a later outside copy can consume
without redoing it. No foreign keys: rows survive deletion of their
Project or account. No token or secret value is ever stored.

- `format_version` — per row, `1` at first. Additive columns only; a
  later version is read for its common fields and flagged, never guessed
  at. A writer never writes an older version. Adding nullable columns
  (migration `0094_owner_issuers` adds the six `before_*` / `after_*`
  columns below) does not raise it.
- `id` — UUIDv7 for new rows, unique. Stable identity for an outside
  copy to de-duplicate on. Rows copied from `secret_audit` carry the
  id `backfill-<n>` instead (see [Taking over](#taking-over-secret_audit)).
- `seq` — `INTEGER PRIMARY KEY AUTOINCREMENT`, assigned inside the
  write transaction. SQLite's `sqlite_sequence` is transactional, so a
  rolled-back insert rolls the counter back with it: **a rollback
  leaves no hole, and every hole in `seq` means a row was deleted**
  (proved by a test in `store/audit.rs`). An entry that could not be
  written (for example, the table is gone) likewise leaves no hole,
  only a log line. When retention first deletes rows it records a prune
  checkpoint (lowest remaining `seq`, timestamp, rows deleted), so a
  reader can tell a pruned gap from an unexpected one.
- `ts` — RFC3339 UTC at write time.

**Actor and accountable person use one shape**: `issuer`, `subject`,
`name`, `email`, `proof` — the snapshot a verified (or declared) person
carries, without any token. A person with `proof = declared` is written
as such and is never shown as proven. A Project owner's `issuer` and
`proof` are carried from the owner record and are null when it has
none; they are never guessed. `accountable_source` is `asked` (the person
who asked), `owner` (the Project's owner, the fallback), `not_known`,
or `not_recorded` (rows taken over from `secret_audit`, whose
accountable person was never recorded).

The actor also has a `kind` (`AuditActorKind`): `person`, `device`,
`coordinator`, `worker`, `automatic_rule`, `issue_tracker`, `quark`, or
`unknown`.
A person and a device can both be present — a paired device acting as
the person it was tied to keeps its device id beside the person. When
Quark proves neither, the actor is `unknown` and every identity field
is null; a claimed identity from a header is never written as a person.

`action` is a plain verb for what was tried (§ Names). `result` carries
how it went: `done`, `failed`, `refused` (the gate said no before the
action ran), or `requested` (put off until work finishes).
`target_kind` / `target_id` name what was acted on, ids only.
`project_id` is null for actions outside a Project.

## Names

`<domain>.<verb>`, lowercase, from a fixed domain list, verb in the
plain form. The result column says how it went, so there is no
`secret.delete_failed` beside a `result` — that is `secret.delete`
with `result = failed`.

This team now: `secret.create`, `secret.replace`, `secret.change`,
`secret.change_hosts`, `secret.set`, `secret.delete`, and the same
verbs under `credential.`, `account_key.`, `account_host_token.`,
`classifier_key.`

Sign-ins and refused attempts: `auth.sign_in` and `auth.refuse`
(see [Sign-ins and refused attempts](#sign-ins-and-refused-attempts)).

Reserved for the Engine, names only: `agent.start`, `agent.stop`,
`decision.answer`, `approval.give`, `pr.merge`. Engine writes through
the same writer, with the accountable person passed explicitly (the
person who asked for a task a worker runs) — the writer falls back to
the Project's owner only when the caller gives none.

`owner.change` is used now: `Store::set_project_owner_by` writes it in
the same transaction as the owner change, only when the new owner is
not the same person as before (by issuer and subject, so filling in a
legacy owner's issuer is not a change). `target_kind` is `project`;
`target_id` and `project_id` are the Project's id. The entry carries
six nullable columns, filled only for `owner.change` and
`project.delete`: `before_issuer`, `before_subject`, `before_proof`,
`after_issuer`, `after_subject`, `after_proof` — who the target was
tied to before and after, no names and no emails. No owner before
means all `before_*` are null; an owner whose issuer is not known
keeps `before_subject` (or `after_subject`) set with a null issuer,
never a guess; a removal leaves all `after_*` null. The accountable
person is always passed explicitly: the proven person who made the
change (`asked`), else the owner before the change (`owner`), else
`not_known`. The writer's fallback is not used here, because after the
update it would name the new owner. The repair at start writes no
entry: it corrects the record, the owner stays the same. Nothing else
keeps the former owner's id.

`project.delete` is used now: the handler builds it through
`AuditCall::project_delete`, and `Store::delete_project_audited`
reads the owner again inside the same transaction as the Project's
row goes — an owner changed while agents were stopped, secrets and
files removed is the one named — and writes the entry there, so a
failed write keeps the Project. `target_kind` is `project`;
`target_id` and `project_id` are the Project's id, ids only, never
its name. The `before_*` columns hold the owner it had; the
`after_*` columns stay empty, because a deleted Project has no
owner after. The accountable person is passed explicitly as above:
the proven person who asked, else the owner, else `not_known` (a
declared person is an actor but not proven, so does not make
themselves accountable). When deleting stops part way — Quark
Cloud does not remove a secret, the files cannot be removed, or
the row deletion itself fails — the handler records
`project.delete` with result `failed` through
`AuditCall::record_after`, best effort and with the owner read at
the start of the request, and returns the real error; a later
delete that finishes writes `done`. Stops before any removal (a
wrong name, unlanded work, the engine refusing) write no entry, as
do the plain `Store::delete_project` row removals used for
internal cleanup with no actor to record.

## The writer

One core insert, two call patterns:

- `Store::record_audit_in_tx(tx, entry)` inside a caller's transaction,
  for changes that live in the database: entry and change commit or
  roll back together.
- `AuditCall::record_after(state, entry)` after a change outside the
  database has succeeded (secrets in the keychain or Secrets Manager,
  tokens): the write runs off the async runtime, and on failure it logs
  only action, target and Project — never a value or a token — and the
  change stands.

Handlers build entries from `Extension<Person>` /
`Extension<crate::pairing::Access>` through `AuditCall`, which maps the
old `kind` + `action` pair to the plain verb plus result.

## Taking over `secret_audit`

Migration `0093_audit_log` copies every `secret_audit` row into
`audit_log` (person → actor, old actions → plain verbs with results,
accountable source `not_recorded`, id `backfill-<n>` — not a UUIDv7).
The copy is not one-time only: opening the database reconciles any
`secret_audit` row not yet in `audit_log`, because a schema-92 binary
can still write `secret_audit` after the upgrade and re-upgrade would
skip the migration. The old table stays in place with no new writes,
so existing rows survive; because it then holds names and emails
twice, deletion by age must delete from `secret_audit` in the same
transaction as from `audit_log` — otherwise the next open copies the
row back — and dropping it is a filed follow-up.

## Sign-ins and refused attempts

`crates/quarkd/src/audit_signin.rs`. quarkd sees no sign-in itself —
only requests carrying a proof — so a sign-in is the first request of
a way in after 12 hours without a request from it, not without an
entry: a person active all day gets one entry. A way in is a proven
person's (issuer, subject, proof) exactly as proven, never an email,
or a paired device by its id. A declared person was not proven, so
gets no entry; a paired device proves only itself, and no person is
tied to a paired device, so its entry carries the device id and no
person.

- `auth.sign_in`, result `done`: `target_kind` is the way in (`oidc`,
  `quark_cloud`, `gateway` or `device`), `target_id` the subject or
  the device id. For a gateway note the issuer and subject are those
  of the original sign-in, never the gateway's, and the proof is
  `gateway`. The actor is the person (accountable: the person who
  asked), or the device (accountable: not known).
- `auth.refuse`, result `refused`: `target_kind` is `auth_attempt`,
  `target_id` is a fixed kind from code — `oidc_missing`,
  `oidc_invalid`, `oidc_not_allowed`, `oidc_keys_unavailable`,
  `oidc_page`, `cloud_missing`, `cloud_invalid`,
  `cloud_keys_unavailable`, `device_missing`, `device_unknown`,
  `pair_code`, `gateway_missing`, `gateway_invalid` or
  `gateway_not_configured` — and the new
  `count` column holds how many attempts the entry stands for. The
  actor is `unknown` and the accountable person not known: nothing a
  refused request claims (name, email, subject, address, header) goes
  into the entry or a log. A valid token refused only for its role is
  not a proof refusal and is not counted here.

A first page load is told apart from an attack by method and path: a
`GET` for a non-`/v1` path without a token is sent on to the sign-in
page, so it gets the `oidc_page` kind, still counted hourly like the
others. Hooks sit in one accept and one refuse place in each gate:
`hosted_auth::check` (OIDC), `hosted_auth::check_gateway` (gateway
signed notes), `remote_core::require` (Quark Cloud) and
`pairing::gate` / `Pairing::pair` and `Pairing::check` (devices and
codes). A gateway in front that checks for quarkd without signing a
note, and an open hosted listener, check nothing in quarkd, so record
nothing. A pairing attempt that is
not shaped like a code at all (wrong length or letters) is not
counted under `pair_code`: only a well-formed code that does not
work is.

Last-seen times are kept in memory (bounded; the oldest way in is
evicted past 10,000) and flushed to `audit_last_seen` — only issuer,
subject, proof and time — at most every five minutes per way in, by a
one-minute timer only: a request touches only its own key and never
walks the table or writes for others. The entry's own write also
persists its last-seen time, and a flush always stores the way in's
own last request time, never moving a stored time backwards. Rows
older than 30 days are pruned from the table and from memory about
once a day. Deciding under one lock means two simultaneous first
requests give one entry. Stopping quarkd — by crash, by normal stop,
or by update — can lose up to five minutes of
last-seen updates (so a way in may be recorded again after a restart),
refusal counts pending until the hourly flush or the next attempt, and
writes still in flight. Refusals write nothing per attempt: the first
of a kind is written at once with count 1, later ones are counted in
memory and written when the hour is over — by the timer even when no
further attempt comes — and a new hour starts with its attempt
counted, so there is at most one entry an hour per kind. A valid OIDC
token whose email may not use this workspace is `oidc_not_allowed`,
and a key fetch that fails is `oidc_keys_unavailable` /
`cloud_keys_unavailable`, decided from a typed failure, never from
error text; the answer to the client is unchanged. A gateway note
that `verify` does not accept is `gateway_invalid`, a missing, empty
or unreadable note is `gateway_missing`, and the 503 answer when the
identity file is missing, empty or malformed is
`gateway_not_configured`, each decided from where in the gate it was
refused, never from error text. A failed audit
write never refuses or slows a request; it is logged with the action
and target kind (the way in) only, never the target, which for a
sign-in is the person's id.

## Retention

Not yet decided: no pruning runs on `audit_log` (or `secret_audit`).
When age-based deletion lands it must delete from both tables in the
same transaction: opening the database copies back any `secret_audit`
row missing from `audit_log`, so deleting only from `audit_log`
resurrects the row. Estimate at ~1 KB per entry: 200 actions/day ≈
73 MB/year, 1,000/day ≈ 365 MB/year, 2,000/day ≈ 730 MB/year.
