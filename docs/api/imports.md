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
| `targets/<dir>/project.json` | the Project's settings: name, goal, repos, agent config, dispatch preset, delivery, standing approval, merge targets, icon. No id, paths or anything only true on this machine |
| `targets/<dir>/project.git` | the Project repo as a git bundle: `project.yaml`, `instructions.md`, `dispatch.yaml`, `memory/`, `library/`, `holdout/`, with history |
| `targets/<dir>/lfs/` | the Git LFS objects the Project repo points to |
| `targets/<dir>/issues.jsonl` | Beads issues as `bd export` writes them, with labels, dependencies and comments |
| `targets/<dir>/memories.jsonl` | Beads memories (the `"_type":"memory"` lines of the same export) |
| `targets/<dir>/decisions.jsonl` | decisions, open and answered, with their briefs |
| `targets/<dir>/memory-proposals.jsonl` | memory proposals still waiting for review |

Sign-ins, API keys and tokens are never in a bundle. With `dry_run=true` the route answers with the manifest alone (counts, no file hashes) and writes nothing. An export of a whole Project has one target; splitting a Project into several comes with the importer.
