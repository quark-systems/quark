# Pull requests

The PR center (`crates/quarkd/src/pr_center.rs`) lists every pull request a task reports at `GET /v1/pull-requests`, with checks and reviews read from GitHub through the `gh` CLI every 30 seconds (`--pr-refresh-secs`).

A task's pull requests are the ones whose full URL its worker writes in a status line or gives to a tool, those it gives by number that GitHub confirms, and those Quark finds on the branches its worktree had checked out.

A number (`#226`, `PR #226`, `PR226`, `repo#226`) may be another repository's, an issue, or a pull request the worker only refers to. Quark looks it up in the task's repository when the worker reports it:

| GitHub says | Recorded |
|---|---|
| its head is the task's branch, or a commit made in its worktree | yes, unless another task has it |
| it exists, from other work | only when a `done` opens with it (`done: PR 226 ready`) or gives it as the tool's `pull_request` |
| no such pull request | no |
| nothing (no answer in 15 seconds, `gh` not signed in) | only for such a `done` |

When none of a `done`'s numbers holds up and the task has no pull request, Quark asks GitHub for pull requests on the task's branches before finishing it. A `pr: PR #12` line needs no lookup: it says the pull request is the task's. A number beside a full URL is only a mention.

When GitHub says twice in a row that a repository has no pull request with a number, the entry is marked `missing` and `closed`, so it no longer holds its task in review. If the number is given to a pull request later, the entry picks it up.

## Evidence

Each pull request carries its [verification gate](../configuration/verification-gates.md) results as `evidence`, read from the gate runner's `state/<task>.gates.json` manifest (`quark.gates.v1`).
Traces, screenshots and logs are served at `/v1/pull-requests/{id}/evidence/artifacts/{artifact_id}`.

## Rounds of the review loop

`rounds` lists the [review loop](../engine/verify.md#the-review-loop)'s verdicts, oldest first: each has its `number`, the `head_sha` it judged, its `state` (`running`, `passed`, `failed`, or `error` when it could not run), its `stages` and the `report_url` of its report. `review` has the reviewer (`task_id`, which `GET /v1/tasks/{id}` answers though no list has it, `harness` and `model`), its `summary` and `findings`, and the `url` of the review on the pull request. `verifications` has one entry for each verification driver: its `skill` and `surface`, the verifier (`task_id`, `harness` and `model`), its `summary`, and the `features` it tried, each `passed`, `failed` or `skipped` with a `note`. `accepted_by` names who accepted the change although the round failed. `rounds` is empty where the loop is off.

## Comments and merges

- `POST /v1/pull-requests/{id}/comments` sends a review comment to the owning worker as a steering message.
- `POST /v1/pull-requests/{id}:merge` runs the engine's guarded merge: rebase onto the base branch, re-verify, check main's health, then merge exactly the verified head ([Verification and merge](../engine/verify.md)). It works whatever state the owning task is in: a cancelled, failed, blocked or paused task's pull request still merges, and the merge marks the task done. A pull request no task owns (one the coordinator opened itself) merges from the workspace's checkout of its repo.
- `POST /v1/pull-requests/{id}:close` closes a pull request without merging it, whatever its task's state.
- `DELETE /v1/pull-requests/{id}` takes a stray entry out of the PR center and off its tasks; nothing changes on GitHub. Those tasks never pick it up again. A task in review with no other pull request is marked done, and one whose others all landed is done on the next refresh. Coordinators have it as `remove_pull_request`, and the app as Remove on the pull request's page.
- A task in review whose every pull request was closed without merging is marked failed, which wakes its coordinator.
- A stacked pull request whose base branch's pull request was closed without merging is not retargeted: its branch still carries the closed one's commits. The coordinator is woken (`verify.base_closed`) to rebase it onto the default branch, retarget it as it is, or close it, and a merge is refused with that choice (409 `off_default_branch`). Its worker is told to retarget only when the pull request below merged.
- A Project's `standing_approval` merges its green pull requests without asking, except those of cancelled tasks, those no task owns, and those the review loop is on for whose head has no round that passed or was accepted.

## Events

`pr.updated`, `pr.removed`, `check.updated` and `review.updated` stream changes.
