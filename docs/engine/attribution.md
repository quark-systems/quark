# Who started it, who is accountable

Projects, tasks and agent generations record what started them and
who is accountable for them (quark-oh2, part 1, migration
`0097_attribution`; part 2, migration `0099_agent_generations`).
The records are snapshots in `quark.db`: a later change of owner
or of a person's name does not rewrite them. Nothing personal goes
to the event log, log lines or telemetry — stored event payloads
have their attribution stripped when they are written, and no
token or gateway note is stored anywhere. Project deletion
cascades the copies away with the Project. Pre-change rows read
as not known and are never filled in. No email is asked for or
kept in a column of its own, though with some providers the
stored subject can be an email address.

## The two fields

- `started_by` — what started it: `person`, `coordinator`,
  `automatic_rule`, `issue_tracker`, `quark` or `unknown`. A
  `person` carries the person snapshot (`id`, `name`, `proof`);
  other kinds carry a `ref` (rule id, tracker name, or
  `Cause`) instead. `automatic_rule` and `issue_tracker` are
  reserved: every task starts through the coordinator today.
  `coordinator` carries no `ref` for now, because its generation
  id is not at hand where a task is started.
- `accountable` — one person: the person who asked for the work
  (`asked`), else the Project's owner (`owner`), else, on a Quark
  where a call without a person is declared, its declared person
  (`declared`), else `not_known`. A task's copy is frozen at
  first start; a relaunch, wake or recovery keeps it.

Being accountable changes nothing else by itself: not which sign-ins
run the work, not commit authors, not the "On behalf of" line, no
permission. Only `runs_work` on the Project's owner does those. A
declared or OIDC name never reaches a tracker.

## Passing it on

The coordinator passes the Project's owner as they are now to the
tasks it starts (`started_by: coordinator`); only a turn surely
opened by one verified person's message would name that person, and
Quark cannot tell that today, so the owner is used.

Creating or importing a Project as a person proven by OIDC or by
the gateway's note makes that person its owner with
`ProjectOwner::from_person` (`runs_work` false), so the coordinator's
tasks then name them as accountable. An import that carries an owner
of its own keeps it: a split takes the source Project's stored owner,
a move back takes none. Importing into a Project that already
exists here is refused only for an owner who runs the work, as it
was before accountable-only owners existed. The owner API hands such an owner out with
the opaque person id and cleaned name only; its `user_id` and
`issuer` stay in the store.

The review loop's reviewers and verification drivers start with
`started_by: quark`, `ref` `review` or `verification`. Accountable
is first the accountable person of the task under review, in the
shape it was recorded (asked, owner or declared), else the
Project's owner, else the declared person on a Quark without
sign-in, else not known; a task under review recorded as not known
falls through the same way. A failed record is logged and the
review still starts.

## Declared person

A Quark where a call without a person is declared — a plain
desktop Quark, a `Paired` or an `Open` hosted listener — has one
declared person: issuer `urn:quark:instance:<instance_id>`
stored whole in `declared_person` (never rebuilt from the
`<home>/instance_id` file), a random subject made once (never the
OS user name or an email), name empty, proof `declared`. Every
local call on such a Quark counts as the declared person, also
one made by an agent on the same machine: `declared` means
nobody checked. A gateway in front checks people there but Quark
does not learn who, so a call without a person on `TrustGateway`
is unknown, never declared. A paired device id is kept beside
the person on the start rows, never as the subject; Project
imports pass no device. A declared person passes no check that
needs a sign-in (`records_match` refuses it). A later sign-in is
a new person, never a silent merge. A start recorded after its
task row reaches connected clients with their next refresh.

## Agent generations

Every agent generation — a coordinator start, and each worker,
reviewer or verifier generation — gets one row in
`agent_generations`, taken at the launch. The starter is tied
to the launch itself: the caller records a start under an
opaque random id before calling the engine, and the
supervisor carries only that id into the `Launched` event
(the same id goes on the `Steer` event, so a wake takes the
oldest undelivered message's id). A `Spawn` copies the task's
`started_by` (the coordinator, or Quark for a review or
verification start); a recovery after a crash is Quark's (cause
`recover`, resumed or not), a switch is a `relaunch` naming who
asked for it, or not known when no start was recorded; a
launch carrying no id is "not known", never a guess. A
relaunch, wake or rate-limit move made by a person, or by the
coordinator's own start, names that person (or the
coordinator) from the recorded start; Quark's own messages
name Quark with a short ref. Reviewers and verifiers are
written at the launch from the task's `started_by` ref,
`review` or `verification`. Each entry also carries the
harness and model the launch named, when it named them
(absent when not known), kept when the launch is held.
Accountable is a copy taken at
the launch: for a worker, the task's own copy, then the
person who asked, then the Project's owner, then the
declared person, else not known; for a coordinator, the
Project's owner, then its recorded accountable person,
then the person who asked, then the declared person, else
not known.

The generation recorder reads the supervisor's `Launched`
events and remembers how far it has read in a cursor row,
writing the position after a launch and every 1000 events, so
a restart resumes where it left off and a launch during a
restart is recorded once. The first run after the update
starts at the end of the log: generations before it get no
row, and are not listed. Launches from before this process
started take nothing from today: only the task's own copy
or a recorded start carried by the launch counts. A launch
whose task row has not landed yet is held and flushed when
the row arrives; held
launches older than a day are resolved from their task row
when one exists and dropped when it does not. A recorded
start is kept up to 30 days, for each message sent, launch
or not. A failed
record is retried with a growing wait and the position does
not move past it; it never stops an agent from starting.
Deleting a Project deletes its generation rows with it.

`GET /v1/projects/{id}/agents` lists generations newest
first, with `limit` and `before` (the id of the oldest
generation of the previous page) and a `task_id` filter for
one task. The same rights and person shape apply as for a
task's `started_by` and `accountable`: only the opaque person
`id`, name and proof leave the store.

## Reading it

`started_by` and `accountable` are on the `Task` and `Project` API
schemas; agent generations are read from
`GET /v1/projects/{id}/agents`. The API person holds
`id`, `name` and `proof` only. The `id` is an HMAC over the
stored issuer and subject under a random key made once and kept
in the `attribution_key` table; it is computed when a start is
recorded and stored beside the snapshot. Stored event payloads
are stripped of attribution, Project export is a whitelisted
`BundleProject`, and telemetry sees event types only: none of
them carry a name, issuer or subject.

## Older quarkd

Migration 0097 is additive (tasks/projects columns, pending starts,
declared person and `attribution_key`), and 0099 is additive
(`agent_generations`, held starts and the recorder cursor): an
older quarkd opens the newer database and writes starts without
attribution, read as not known. Going forward again records new
starts and leaves old rows untouched.
