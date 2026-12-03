# Pull requests

The PR center (`crates/quarkd/src/pr_center.rs`) lists every pull request a task reports at `GET /v1/pull-requests`, with checks and reviews read from GitHub through the `gh` CLI every 30 seconds (`--pr-refresh-secs`).

## Evidence

Each pull request carries its [verification gate](../configuration/verification-gates.md) results as `evidence`, read from the gate runner's `state/<task>.gates.json` manifest (`quark.gates.v1`).
Traces, screenshots and logs are served at `/v1/pull-requests/{id}/evidence/artifacts/{artifact_id}`.

## Comments and merges

- `POST /v1/pull-requests/{id}/comments` sends a review comment to the owning worker as a steering message.
- `POST /v1/pull-requests/{id}:merge` runs the engine's guarded merge: rebase onto the base branch, re-verify, check main's health, then merge exactly the verified head ([Verification and merge](../engine/verify.md)). It works whatever state the owning task is in: a cancelled, failed, blocked or paused task's pull request still merges, and the merge marks the task done. A pull request no task owns (one the coordinator opened itself) merges from the workspace's checkout of its repo.
- `POST /v1/pull-requests/{id}:close` closes a pull request without merging it, whatever its task's state.
- A task in review whose every pull request was closed without merging is marked failed, which wakes its coordinator.
- A stacked pull request whose base branch's pull request was closed without merging is not retargeted: its branch still carries the closed one's commits. The coordinator is woken (`verify.base_closed`) to rebase it onto the default branch, retarget it as it is, or close it, and a merge is refused with that choice (409 `off_default_branch`). Its worker is told to retarget only when the pull request below merged.
- A Project's `standing_approval` merges its green pull requests without asking, except those of cancelled tasks and those no task owns.

## Events

`pr.updated`, `check.updated` and `review.updated` stream changes.
