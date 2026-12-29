# Audit log

`crates/quarkd/src/store/audit.rs` (writer) and
`crates/quarkd/src/api/audit.rs` (`AuditCall`, for the API). One table,
`audit_log` in `quark.db`, migration `0093_audit_log`; sign-ins and
refused attempts add `count` and the `audit_last_seen` table in
migration `0095_audit_signin`. Reading is `POST /v1/audit-log/search` and
retention is `GET`/`PUT /v1/audit-log/settings` (see
[Reading](#reading) and [Retention](#retention)); there is still no
event, no export, no log line and no telemetry.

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
who asked), `owner` (the Project's owner, the fallback), `declared`
(the declared person of a Quark without sign-in, when no proven asker
and no owner were given), `not_known`,
or `not_recorded` (rows taken over from `secret_audit`, whose
accountable person was never recorded). The accountable person is
chosen by the same rule as Projects and tasks
([attribution.md](attribution.md)): a proven person who asked, else
the Project's owner, else the declared person, else not known — so a
declared person never takes the place of an owner.
`accountable_source` is plain text with no list of values to check
against, so an older quarkd opens the database and reads rows with
`declared` as stored, without failing; no migration is needed.

The actor also has a `kind` (`AuditActorKind`): `person`, `device`,
`coordinator`, `worker`, `automatic_rule`, `issue_tracker`, `quark`, or
`unknown`.
A person and a device can both be present — a paired device acting as
the person it was tied to keeps its device id beside the person. A
paired device with no person stays the actor: kind `device` with its
id, as before, because Quark knows it was that device; the declared
person never stands in for it. Only a call with neither a person nor
a device, made by a caller, takes the declared person as actor: when
`Store::local_person()` returns one (a plain desktop, `Paired` or
`Open` Quark), the actor is that person — kind `person`, proof
`declared`, never proven, with no name and no email. The accountable
person does not change with the actor: the owner, else the declared
person. The declared person is made by Quark itself from the stored
instance identity, never claimed by a caller, and `declared` means
nobody checked — an agent's local call included. Where a gate checks
people (Quark Cloud, OIDC, a trusted gateway with or without the
signed note) there is no declared person, so a call without a person
stays `unknown`. When Quark proves neither, the actor is `unknown`
and every identity field is null; a claimed identity from a header
is never written as a person. Quark's own background work is not a
call a caller made and never names the declared person.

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
entry: a change of owner made by an older version after a rollback is
not recorded. Nothing else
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
the proven person who asked, else the owner, else the declared
person, else `not_known`. When deleting stops part way — Quark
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

## Reading

`POST /v1/audit-log/search` with a JSON body returns entries,
newest first by default (`"order": "oldest"` for the other way),
with `Cache-Control: no-store`. It is a `POST` with a body, not a
`GET` with query parameters, because a person filter can be an
e-mail address and addresses in a request line end up in access
logs. Unknown fields are refused (400), and an empty object
gives the newest page. `limit`, `before` and `after` are numbers
in the body. Paging is by `seq` with plain cursors: `before`
(only `seq` below it) and `after` (only `seq` above it); `limit`
defaults to 50 and is clamped to 200. An outside copy resumes
with `"after": <last seq>`: new entries have higher `seq`, so
they never repeat or shift a page started from a cursor.
Filters, all bound parameters, never text in SQL: `project_id`,
`action` (exact, or a domain such as `secret.` for every action
in that domain), `result`, `target_kind`, `target_id`, a person
by `issuer` and `subject` together (as actor or accountable),
and a time range `from` (inclusive) to `to` (exclusive),
compared as times so different RFC 3339 shapes of the same
instant compare equal. A bad value is a 400; body values go
into no log line and no logged error text.

Each entry carries every stored field: `actor` and `accountable` as
person objects (`issuer`, `subject`, `name`, `email`, `proof`, plus
`proven`; `proven` is false for `proof = declared`, a person not
confirmed), `accountable.source`, `before`/`after` for the owner
change entries, and `count` for refusals. A row with a
`format_version` newer than this build knows is returned with its
common fields and `unknown_format: true`, never guessed at. The
answer also carries `pruned` — up to which `seq`, and the time of
the newest entry, entries were deleted by age, how many in all and
when — and the current `retention_days` (null = keep everything),
so a reader can tell deleted entries from missing ones.

### Who may read it

Administrators only. On Quark Cloud that is the admin role:
`remote_core::action_for` gives every method under `/v1/audit-log`
`Action::Admin`, so viewers and members are refused (403); node
tokens, core tokens and requests with no token are 401, counted as
refused sign-ins. On a person's
own computer, a paired device, or behind a gateway or an own
sign-in service there are no roles, so whoever has full access to
that Quark may read it — the hosted gates insert the verified
person or paired device and add no further check. The hosted
listener that checks nobody (`--hosted-allow-anyone-unsafe`)
refuses the route outright (501 `audit_log_disabled`), the same
way it refuses secrets: whoever can reach it is not checked.
The route is not mounted on any sub-router or tool given to
coordinators or workers. This stops accidents, not a worker that
means harm: agents run as the same user on the machine and can
still read `quark.db` directly. Entries stay out of `/v1/events`,
`/v1/activity`, exports, side chats, log lines and telemetry.

## Retention

One setting for the whole Quark, kept with its other machine-wide
settings in `preferences` (migration `0096_audit_log_retention`):
a number of days, or keep everything. `GET`/`PUT
/v1/audit-log/settings`, administrators only under the same rules
as reading. Default 365 days; allowed 30 to 3650 days; a request
for anything else is a 400 and changes nothing. A change writes an
`audit_log.change_retention` entry in the same transaction as the
change, with the old and new period in `target_id`
(`retention:365->90`, `retention:90->keep_all`), actor and
accountable as elsewhere.

Housekeeping deletes by age about once a day, never in the first
five minutes after a start, in batches of 500 per transaction, so
other writes are not held up and a first run with a big backlog
takes several passes. Each batch deletes from `audit_log` **and**
`secret_audit` in the same transaction and updates the prune
checkpoint in `audit_log_prune` (highest deleted `seq`, time of
the newest deleted entry, total deleted, when) — opening the
database copies back any `secret_audit` row missing from
`audit_log`, so deleting only from `audit_log` would resurrect
the row. `audit_last_seen` has its own 30-day rule and is not
touched by this. An unreadable or invalid stored period deletes
nothing and logs a warning; it never falls back to a shorter
period. A failed batch rolls back whole and stops no request.

Times are compared as times, not as text, after a first,
wider text filter on the `audit_log_ts` index (one day beyond
the bound, in UTC — an offset is at most 14 hours, so one day
is enough). Rows with an unparseable or future timestamp are
never deleted. Clock guard:
nothing is deleted while the newest entry itself is older than
the period (the cutoff is later than the newest entry), so in a
Quark that nobody uses, old entries stay until the next entry is
written. The guard only holds while no entry has been written
with the wrong clock: if the clock runs years ahead and
something is recorded, older entries are deleted. Estimate at ~1 KB per entry:
200 actions/day ≈ 73 MB/year, 1,000/day ≈ 365 MB/year,
2,000/day ≈ 730 MB/year.
