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
  `propose_split`, on the same revisions, sending the teams or the `path` of
  a JSON file in its workspace that holds them. It has no tool to apply one.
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

## Handing work to another Project, and merging

Work goes from one Project to another that exists with a plan of its own
(`crates/quarkd/src/api/project_transfer.rs`), kept and reviewed as a
split's is. The Projects need not be in one group.

- `PUT /v1/projects/{id}/transfer` with `{"spec": TransferSpec, "revision": n}`
  writes the plan: `to`, and `issues`, `labels`, `memories`, `decisions` and
  `artifacts`, or `merge` alone to hand over everything and archive this
  Project. `GET` reads it, `DELETE` discards it. A Project has one plan; a
  new one written over an applied transfer gives up undoing that one.
- The coordinator reads the plan with `transfer_plan` and writes it with
  `propose_transfer`, naming the other Project by id or name. It has no tool
  to apply one.
- In the app this is Settings > Lifecycle, under Hand work to another project
  and Merge into another project, and `#/p/<project>/transfer`
  (`app/src/screens/TransferPlan.tsx`). A merge takes everything, so the app
  writes its plan itself; the coordinator picks what to hand over. Dropping a
  team from its office's Overview is a merge into the office, or
  `PUT /v1/projects/{id}/parent` with no parent.
- `GET .../transfer/preview` changes nothing: `items` with where each goes,
  `links` (dependencies that will cross the two Projects), `joined` (links
  between them that become ordinary dependencies) and `checks`.
- Blocking checks: an issue with a worker or an open pull request
  (`issue_in_work`), an issue id the other Project uses for something else
  or has open (`issue_id_taken`), and an unanswered decision
  (`decision_open`). A merge also waits for every worker (`workers_running`)
  and refuses a program office that still has teams (`has_teams`).
- `POST /v1/projects/{id}:transfer` with the reviewed `revision` applies it.
  Everything arrives before anything leaves: issues with their ids, history
  and status, memories, and library files with their versions. Then the
  issues here are closed as "Moved to <project>", the memories forgotten and
  the files removed. Links with any Project follow their issue. A team that
  merges back into its office reopens the copies the split closed.
- A memory key or library file name the other Project uses for something
  else gets "-from-<project>" (`memory_renamed`, `file_renamed`); a renamed
  file arrives without its earlier versions, which stay in this Project
  repo's history.
- An answered decision is copied: the log of the Project that made it stays
  whole. A merge copies them all, takes the open memory proposals and adds
  the repos the other Project lacks. Instructions, dispatch rules, standing
  rules, settings, secrets and the cloud account stay with the archived
  Project (`settings_stay`, `access_stays`).
- `POST /v1/projects/{id}:untransfer` undoes it by the same steps the other
  way, so work done on the issues, memories and files since comes back with
  them. It is refused (`undo_blocked`) while a worker is on one of the
  issues, or when anything went on to a third Project. A memory comes back
  under a new key when one was written here under its own since. `GET .../transfer/undo`
  says beforehand. Repos a merge added stay in both.
- One that stops part way stays `applying`: apply it again to finish, or
  undo it. What it carries waits in `<home>/transfers/<project>/`, and
  `start_task` refuses an issue on its way.
- On a Quark Cluster the caller must own both Projects, or be an admin.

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
  inbox, and `group` shows when the office last wrote to each team and
  whether a status report came since. `handoff` files an issue in the team's tracker, recorded as the
  office coordinator's, and tells the team's coordinator.
- A note wakes the coordinator with its whole text. Only when the items of
  one wake are too long to type together are the longest cut, and the wake
  says so.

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
- The left list shows teams under their office (`topLevel` in
  `app/src/shell/groups.ts`). They fold away, and the folded office's count
  adds theirs. An office in a collection brings its teams; a team in a
  collection without its office stands alone and says whose team it is.
- The project header says "Program office" or "Team of …" over the name,
  which opens a menu of the office and its teams on the same tab.
- All projects frames an office's card with its teams', and quick search
  finds teams by their office's name.
- An office's Overview lists its teams, each with its work under way, open
  decisions, and which projects it waits for or holds up, counted from the
  open issue links; a team's Overview names its office and says the same.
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
- Coordinators are asked to link (`crates/quarkd/src/link_prompt.rs`):
  their "Your group" layer says when to, and `issue`, `create_issue` and
  `update_issue` end with "Not linked" when the issue names an open issue
  of the group that it has no link with. `report_status` says so when it
  names a team that none of the reporter's issues waits for. Quark never
  links on its own: naming an issue is not always waiting for it.
- A coordinator reads the group's other trackers with `issues` and
  `project`, or `issue` and `<project>:<issue>`, and `group` lists the open
  links of its own issues, or of each team's for a program office.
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
