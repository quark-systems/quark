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
  some Projects on Local and some on a Cluster, are out of scope, so
  `:move` refuses a team or its office alone (409 `in_group`) and moves the
  whole group with `group: true` ([imports.md](../api/imports.md#moving-a-group)).
- On a Cluster, setting a parent needs the member role. quarkd lets only
  the owner of both Projects, or an admin, set it.

## From a split

A `SplitSpec` may name one of its targets as `parent`. The manifest records
that target's directory. Importing then makes it the parent of every other
target imported, unless a target already has a parent.
`quarkd export <project> --split <dir> --rest <name>` names the `--rest`
target, the program office, as the parent. That target also takes the
memories that more than one team lists: group memory lives in the parent.

## Splitting where the Project lives

Splitting a Project is separate from moving it: split it on the Quark it
runs on, then move the group if you want to
(`crates/quarkd/src/api/project_split.rs`).

- `PUT /v1/projects/{id}/split` with `{"spec": SplitSpec, "revision": n}`
  writes the plan. `revision` is the plan it changes (0 for a first one);
  a plan changed since is refused with 409. `GET` reads it and `DELETE`
  discards it.
- The coordinator reads the plan with `split_plan` and writes it with
  `propose_split`, on the same revisions. It has no tool to apply one.
- Each target becomes a team. The Project itself becomes the program
  office and keeps what no team takes, so a plan has no `rest` and no
  `parent`. Decisions and memory proposals stay with the office.
- `GET /v1/projects/{id}/split/preview` works the plan out and changes
  nothing: counts per team, dependencies that become links, what stays
  (`left_behind`) and `checks`. An issue with a worker on it, or whose pull
  request is not landed, cannot change Projects (`issue_in_work`, blocking).
  `items` lists every issue, memory and library file with the `target` that
  takes it, for the app's review screen.
- Refused with 400: a team (split its office), an archived Project, and one
  whose issues live in another tracker.
- `POST /v1/projects/{id}:split` with the reviewed `revision` applies it.
  The teams are made from a bundle, as a move makes them, and become teams
  of the Project. Then the Project gives up what they took: open issues are
  closed as "Moved to <team>" (never deleted, so references hold), memories
  forgotten and library files removed in one commit. Dependencies between
  Projects become links, and links from other Projects follow the issue.
- A team not set up in time leaves the split `applying`; apply again to
  finish it. `running` on the plan says whether it is still being applied or
  stopped part way. The bundle waits in `<home>/splits/` until then, and
  `start_task` refuses an issue that is on its way to a team.
- `POST /v1/projects/{id}:unsplit` undoes it: the teams are archived and
  what they took is back as it was. Work in a team since stops the undo
  (`work_since`) unless `discard_work` is set; that work stays in the
  archived team. `GET .../split/undo` says beforehand what that is.
- In the app this is Settings > Lifecycle > Split into teams, and
  `#/p/<project>/split` (`app/src/screens/SplitPlan.tsx`). Moving an issue
  out of a team that takes it by a label replaces that label with the ids of
  the team's issues, so issues that get the label later no longer join it.
- `DELETE .../split` on an applied split forgets how to undo it, so the
  office can plan another.
- A team does not get the Project's secrets or cloud account
  (`access_stays`, a warning).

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
## Briefs

- A coordinator's prompt has a "Your group" layer, written by quarkd to
  `.quark/group.md` in the workspace each coordinator pass
  (`crates/quarkd/src/group_brief.rs`). A team's names its program office
  and the office's goal, the other teams, the office's charter (its
  Project repo's `instructions.md`, cut at 16 KiB), the group's plan (the
  office's pinned artifacts) and which tools reach the office. A program
  office's lists its teams and says its memory is the group's.
- The layer holds nothing that changes by the hour, so the prompt changes
  (and an idle coordinator restarts on it) only when the group, the
  charter or the pinned plan does. `group` shows the group as it is now.
- A team's workers get the group's memory in their briefs and from
  `recall`: `WorkerMemory` adds the program office's memories to the
  team's own, and the team's own win where both have a key.

## In the app

The app calls a parent a **program office** and its children **teams**
(`app/GLOSSARY.md`); it never says parent, child or group.

- Settings › General › Program office puts a Project under an office or
  takes it out (`PUT /v1/projects/{id}/parent`). It offers only top-level
  Projects, and an office, which has teams, cannot pick one.
- An office's Overview lists its teams, each with its work under way and
  open decisions; a team's Overview names its office.
- A team's Library shows the office's artifacts in their own section, opened
  in the office (`app/src/projectGroups.ts` finds the office and teams from
  the loaded Projects).
- A decision a team asked in its office carries `brief.team`, and the
  Decisions list marks it "From the team …".

## What it replaced

Firstmate's second mates and the slice 7 `quark-subcoordinator` crate
(persistent coordinator homes on SSH hosts, never wired into quarkd) are
gone: every Project's coordinator runs under quarkd, and a group of
Projects replaces a first mate over second mates. `quark-runtime` stays for
reaching hosts ([runtimes.md](runtimes.md)).

## Issues across Projects

An issue can wait for an issue in another Project on the same Quark, such
as a team's issue on another team's (`crates/quarkd/src/cross_links.rs`).

- The link is a row in `project_links` (the waiting issue and its
  blocker). A split records the ones it cut; coordinators and the app add
  and remove them.
- When the waiting Project keeps its issues in Beads, a human gate titled
  "Waits for <Project>: <id> <title>" blocks the issue, so it leaves
  `bd ready` and the coordinator's `issues` ready list. Beads lists gates
  only with `--include-gates`, which Quark's listing passes. A Project on
  an external tracker records the link without a gate.
- Every 30 seconds quarkd reads each open link's blocker in its own
  Project's tracker. Once it is closed, quarkd resolves the gate, marks
  the link resolved (`resolved_at`) and leaves the waiting coordinator a
  note: "Engine:eng-12 closed, so lake-4 no longer waits for it."
- Coordinators write a blocker in another Project as `<project>:<issue>`,
  naming the Project by name or id, in `create_issue` and
  `update_issue`'s `blocked_by` and `unlink`. `issue` lists what an issue
  waits for in other Projects and what waits for it.
- API: `GET /v1/projects/{id}/links` (both sides, with titles where the
  trackers answer), `POST` (`{issue_id, depends_on_project,
  depends_on_issue}`; the blocker must be open) and `DELETE` (the same
  three as query parameters), which resolves the gate. Members may add
  and remove links on a Cluster.

In the app, an issue's Blocked by lists the issues it waits for in other Projects (with their
Project's mark), and a Blocks section lists the issues elsewhere that wait for it. The gate
itself never shows as an issue.

## Next

- Phase 4: the firstmate import creates second mates as team Projects.
