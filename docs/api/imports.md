# Imports

`POST /v1/imports/firstmate` seeds Quark from an existing firstmate home (`crates/quarkd/src/api/firstmate_import.rs`, `crates/quarkd/src/firstmate/`). What each kind of firstmate data becomes is in [Importing from firstmate](../configuration/firstmate-import.md).

| Field | Meaning |
| :--- | :--- |
| `home` | absolute path of the firstmate home (the directory with `data/`, `config/`, `state/`, `projects/`) |
| `dry_run` | report what would happen and change nothing |
| `projects` | only these firstmate projects, by name; all when empty |
| `routes` | id prefix to project name for backlog items nothing else routes, such as `{"magenta-": "magenta-mono"}`; the longest prefix wins |
| `include_archive` | also import `data/done-archive.md`'s done items (often thousands) |
| `wait_secs` | how long to wait for each new Project to provision and get its Beads database (default 120) |

The response lists every category firstmate stores locally with what became of it (`imported`, `present`, `pending` or `not_imported`), each Project, the backlog items that could not be routed (`unrouted`) and notes.
The call answers when it is done rather than reporting progress as events: a Project still provisioning after `wait_secs` is `pending`, and the same request again finishes it.
It is safe to repeat: Projects are found by name, beads by their `firstmate:<id>` label, memory by an `entry` key, and a `dispatch.yaml` that was edited since the Project was created is kept.

## Project bundles

`GET /v1/projects/{id}/export` writes a Project as a `quark.project.v1` bundle, so another Quark (Local or a Quark Cluster) can take it over (`crates/quarkd/src/project_export.rs`, quark#614). The CLI is `quarkd export <project> [-o file] [--dry-run]`.

The bundle is a gzipped tar:

| Path | Holds |
| :--- | :--- |
| `manifest.json` | format, when it was written, the source Project, and per target its counts, its Project repo's `main` and the SHA-256 of every file |
| `targets/<dir>/project.json` | the Project's settings: name, goal, repos, agent config, dispatch preset, delivery, standing approval, merge targets, icon, memory charter. No id, paths or anything only true on this machine |
| `targets/<dir>/project.git` | the Project repo as a git bundle: `project.yaml`, `instructions.md`, `dispatch.yaml`, `memory/`, `library/`, `holdout/`, with history |
| `targets/<dir>/lfs/` | the Git LFS objects the Project repo points to |
| `targets/<dir>/issues.jsonl` | Beads issues as `bd export` writes them, with labels, dependencies and comments |
| `targets/<dir>/memories.jsonl` | Beads memories (the `"_type":"memory"` lines of the same export) |
| `targets/<dir>/decisions.jsonl` | decisions, open and answered, with their briefs |
| `targets/<dir>/memory-proposals.jsonl` | memory proposals still waiting for review |
| `targets/<dir>/memory-book.jsonl` | optional: each memory's kind, topic, age and reads, and the archived memories with their text |

Sign-ins, API keys and tokens are never in a bundle. With `dry_run=true` the route answers with the manifest alone (counts, no file hashes) and writes nothing. An export of a whole Project has one target; `POST /v1/projects/{id}/export` with a split (below) writes one target per new Project.

### Splitting a Project

`POST /v1/projects/{id}/export` takes a `SplitSpec` as JSON and writes one target per entry. A target takes the issues it names by id or label, and the memories (by key), decisions, memory proposals and library artifacts (by id or slug) it names. It may narrow `repos` to some of the Project's repos by name and change the `goal`. At most one target has `rest: true` and takes everything no other target names. Naming something the Project lacks, or giving one item to two targets, is a 400.

- A dependency between issues that land in different Projects is cut from the issue and listed in the manifest's `links`. A dependency on an issue no target takes points at the source Project.
- Each target's Project repo keeps its history and leaves out, in one more commit, the artifacts other targets take. A target's `instructions` replace `instructions.md` in that commit.
- What no target takes is counted in `left_behind` and stays in the source Project. The source is not changed.
- Importing records each link in `project_links`, by the ids the targets became, and `GET /v1/projects/{id}/links` lists a Project's links in both directions. Each target of a split gets a new id that is the same every time that bundle is imported. A target with no repos that brings a Project repo, such as a program office, is provisioned so it gets a workspace and a coordinator.

#### A split planned as files

`quarkd export <project> --split <plan dir> [--rest <name>] [--dry-run | --print-spec]` builds the `SplitSpec` from a folder with one `teams/<team>/` directory per new Project (`crates/quarkd/src/split_plan.rs`):

| File | Becomes |
| :--- | :--- |
| `project.yaml` | `name`, `goal`, and `repos` from `workspace.sources[].name`. When it is not valid YAML (an unquoted goal with a second `: `), these lines are read as they are. |
| `issues.jsonl` | `issues`: each line's `id` |
| `memories.jsonl` | `memories`: each line's `key` |
| `artifacts.txt` | `artifacts`: the library folder of each listed path (`#` lines are comments) |
| `instructions.md`, `first-sprint.md` | `instructions`: the first, then the second under `## First sprint` |

A memory that more than one team lists is the group's: with `--rest`, a last target of that name (the program office) takes it along with everything no team takes; without it, the memory stays in the source Project. `--print-spec` prints the JSON and reaches no daemon.

### Preflight

The export's manifest and the import's report carry `checks`, each `warn` (worth knowing) or `block` (the target is not imported until it is fixed). On export:

- `repo_resolved`: a repo that is a local folder is replaced by its `origin`. `repo_local` (block) when it has none.
- `memory_host_bound`: a memory that mentions a home folder path, the local host, the Keychain, 1Password, a passkey or a cache stays in the source Project unless a target names it.
- `workers_running`: workers still at work; a move waits for them to reach review or be cancelled.

On import (also in a preview):

- `repo_local` (block): the bundle still names a folder on another machine.
- `no_agent` (block): no agent is set up here.
- `coordinator_switched`: the coordinator's agent is not set up here, so it runs on the first one that is.
- `dispatch_rebuilt`: `dispatch.yaml` named agents that are not set up here. Once the Project is ready its rules are refilled from this Quark's agents, the coordinator's first (the same fill as the default rules), and committed to the Project repo. The report's `dispatch` says whether it changed.

### Importing a bundle

`POST /v1/imports/project` takes the bundle as its body (`application/gzip`, at most 4 GiB) and makes each target a Project (`crates/quarkd/src/api/project_import.rs`). The CLI is `quarkd import project <bundle> [--dry-run] [--wait-secs N]`. A Quark Cluster's gateway routes by Project id, so it also serves `POST /v1/projects/{id}/import`, which takes only a one-target bundle of Project `id`.

- The bundle is unpacked and checked before anything is written: the format must be `quark.project.v1`, links and paths outside the bundle are refused, and each target must hold exactly the files its manifest lists, with matching hashes. A bad bundle is a 400.
- A one-target bundle keeps the source Project's id (the Project moves); each target of a split gets a new id, the same one every time that bundle is imported.
- The Project repo is laid down from `project.git` (its `main` must be the manifest's `project_repo_head`) with its LFS objects, before provisioning, which keeps it. The Project is created through the same path as `POST /v1/projects`, so it needs an agent here and the caller owns it. Standing approval, merge targets and the icon follow once it is ready.
- Decisions keep their id, number, state, brief and answer, no longer tied to a task or a standing rule. Their engine id is `quarkd/import/<id>`: no engine holds them, so answering one only tells the coordinator.
- Memory proposals still under review keep their id and state. Beads issues and memories are upserted with `bd import`, keeping their ids.
- With `dry_run=true` the bundle is checked and the report says what would be made. A Project not ready within `wait_secs` (default 120) is reported `pending`; importing the same bundle again finishes it and counts what is already there as `present`.
- A bundle of many Projects takes minutes. After 20 seconds the answer starts anyway, a 200 with a space every 10 seconds ahead of the JSON, so that nothing in between (CloudFront gives up after 60 silent seconds) cuts the connection. An import that fails after that answers its `error` in that 200, so look for `error` before reading the report. `:move` and `:return` answer the same way (`crates/quarkd/src/api/long_answer.rs`).
- The import goes on when the caller leaves. Asking again waits for the one still going on, then reports what it made; settings an earlier import did not get to are applied then, and a Project whose setup failed is set up again.
- Decisions go in after the issues, because each gets an issue of its own. An issue import that conflicts with another writer of the same Beads database, such as the Project's coordinator, runs again by itself for a while before the Project is reported `pending`.
- On a data plane any member may import (it creates a Project). A bundle whose Project is already there and owned by someone else is refused with 409.
- A Quark Cluster refuses an import, and a new Project, that would take it past 90% of its memory: 507 `low_memory`, before the bundle is read (`crates/quarkd/src/memory_guard.rs`). It counts 1 GiB for each Project (`projects=N`, default 1) and five times the bundle's size, keeps that room while the import runs so two at once can't both take it, and counts again from the bundle's own list of Projects not here yet before making any. A split and a Move back are checked the same way. `GET /v1/imports/room?projects=N&bytes=B` asks first: 204 when it fits. `:move` asks before it exports and again before it sends.
- No sign-in, key or token comes with a bundle. The person adds their own agents where the Project now runs.

### Moving a Project

`POST /v1/projects/{id}:move` with `{"to": "<target base URL>", "token": "<short-lived token>"}` moves the whole Project to another Quark, such as the person's Cluster through its gateway (`crates/quarkd/src/api/project_move.rs`). The desktop app gets the token from Quark Cloud and hands it over; quarkd uses it for this request only and never stores it.

1. Refused with 409 `in_group` for a team, or a program office with teams: a group's memory, handoffs and issue links only work inside one Quark, so none of it moves alone. Move the whole group with `group`, below, or take the team out of its office first (`PUT /v1/projects/{id}/parent`). Refused with 409 `workers_running` while any worker is still at work (queued, running, waiting on a decision, blocked or paused): it must reach review or be cancelled first. Refused with 409 `preflight` when the export has a blocking check.
2. The Project is exported and streamed to the target's `POST /v1/projects/{id}/import`, keeping its id.
3. When the target reports it imported, the Project here is frozen: archived, its coordinator stopped, and the move recorded in `project_moves` with a generation that counts moves. `:unarchive` is refused while it is moved. When the target is still setting the Project up, nothing here changes and moving again finishes it.

`GET /v1/projects/{id}/move` returns the latest move. `POST /v1/projects/{id}:unmove` with a token undoes it: the target's copy is archived first (a 404 there counts as gone), then the Project here is unarchived and its coordinator resumes. Work done at the target since the move stays there.

`POST /v1/projects/{id}:return` with a token is Move back, which brings that work too. It is refused with 409 `workers_running` while workers are at work at the target (read from its `GET /v1/projects/{id}/tasks`). Otherwise the target's copy is archived first, so it stops acting, then exported from its `GET /v1/projects/{id}/export` and imported here over the frozen copy: the Project repo's branches take the target's, decisions answered there are answered here, and Beads issues, memories and memory proposals are added or updated. Then the move is recorded as returned and the Project here runs again. If the export or import fails, the target's copy is unarchived and nothing here changes.

#### Moving a group

With `"group": true` on `:move`, naming any Project of a group, the program office and all its teams move together, archived teams included.

- The bundle's format is `quark.group.v1`: one target per Project, each with the `project_id` it keeps, `archived` when it was, and `links` between their issues. `GET /v1/projects/{id}/export?group=true` serves the same bundle, and `dry_run=true` previews it. A Quark that predates this format refuses the bundle and changes nothing.
- It goes to the target's `POST /v1/imports/project`. The Projects here freeze only once every one is imported. Moving again finishes a move the target reported `pending`.
- Beads gates are not exported. The target makes a new gate for each open link within 30 seconds.
- An open issue link with a Project outside the group stops the move: preflight blocks with `linked_outside`, for a Project moving alone too. `DELETE /v1/projects/{id}/links/outside` removes those links and comments on each waiting issue what it waited for.
- `:unmove` and `:return` on any member take the whole group, teams added there since included. An archived team stays archived.
- `moved=true` on an import says the bundle is a move, so copies an earlier undo left archived there take the new state and run again.

#### Moving as teams

With `split` (a `SplitSpec`, as `POST /v1/projects/{id}/export` takes) the Project moves as several Projects, such as teams and the program office they belong to. The split bundle goes to the target's `POST /v1/imports/project`, each Project there gets its new id, and the teams are put under the spec's `parent`. The Project here is frozen once every one of them is imported, and the move records them (`targets` on `GET /v1/projects/{id}/move`). `:unmove` archives every one of them there. `:return` is refused with 409 `split_move`: there is no one copy to bring back.

`GET /v1/projects/{id}/split-plan[?rest=<name>]` reads the plan a coordinator keeps in its workspace's `export/teams/<team>/` (the layout `quarkd export --split` reads) and answers the spec, with a last target of `rest` (default `Program office`, empty for none) taking what no team takes. A memory or library file several teams list goes to that target. 404 when there is no plan. The desktop app does not offer this: restructuring a Project is separate from moving it.

On a Quark Cluster, `:move`, `:unmove`, `:return`, `:archive` and `:unarchive` need the member role, and quarkd lets only the Project's owner or an admin take them. A Project on a Cluster moves to another Cluster the same way, with `:move` on the Cluster it runs on.

