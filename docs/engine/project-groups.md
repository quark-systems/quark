# Project groups: parent Projects

A Project may belong to one parent Project (quark#614). The usual parent is a
program office: a Project with no code repos that holds the plan, the
decisions that span teams, and the memory every team shares. Its children
are team Projects, each with its own repos, coordinator and workers.

## The relation

- `Project.parent_id` names the parent. `PUT /v1/projects/{id}/parent` with
  `{"parent_id": "<id>"}` sets it, and `null` clears it.
  `GET /v1/projects/{id}/children` lists the children, oldest first
  (`crates/quarkd/src/api/project_parents.rs`).
- Groups are one level deep. A parent has no parent, and a Project with
  children gets no parent (409). A Project is never its own parent.
- When a parent is deleted, its children stay and lose the parent.
- A parent and its children run on the same Quark. On Quark Cloud that is
  the owner's runtime, which holds all their Projects. Hybrid groups, with
  some Projects on Local and some on a Cluster, are out of scope.
- On a Cluster, setting a parent needs the member role. quarkd lets only
  the owner of both Projects, or an admin, set it.

## From a split

A `SplitSpec` may name one of its targets as `parent`. The manifest records
that target's directory. Importing then makes it the parent of every other
target imported, unless a target already has a parent.
`quarkd export <project> --split <dir> --rest <name>` names the `--rest`
target, the program office, as the parent. That target also takes the
memories that more than one team lists: group memory lives in the parent.

## Coordinator tools

- `group` shows the parent, the teams beside this one (or the teams under
  it), the parent's open decisions and its library.
- `read_artifact` falls back to the parent's library, so a team reads the
  plan by its id or slug. A team cannot change the parent's artifacts.
- `ask_user` with `parent: true` opens the decision in the parent under the
  key `child/<team id>/<key>`, with "From <team>:" before its context. The
  answer goes to the parent's coordinator, and to the team's coordinator as
  a decided note (`api/routes.rs`).
- `report_status` leaves a note in the parent coordinator's inbox.

- `group_memory` lists the parent's Beads memories, or shows one by key.
  Group memory is the parent's own memory: a program office changes it
  with `remember`, `revise_memory` and `forget_memory`, reviewed by the
  person as usual, so no separate push is needed.
- For a program office, `group` lists each team with its tasks under way
  and open decisions. `send_to_team` leaves a note in a team coordinator's
  inbox. `handoff` files an issue in the team's tracker, recorded as the
  office coordinator's, and tells the team's coordinator.
- Briefs: a child's coordinator and workers get the parent's charter and
  group memory.
- App: the parent's Overview lists its teams, and Project Settings sets the
  parent.
