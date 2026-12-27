# Review loop

On each push to a worker's pull request Quark runs a round: the repo's checks, another agent's review, and an agent that uses the app. It reports on GitHub, sends failures back to the worker, asks a person after three failed rounds in a row, and marks the pull request ready once a round passes.

## Sub-features

- `loop-switch`: off for every Project until someone turns it on under Settings, Merging.
- `loop-checks`: a failed check fails the round before any agent is started.
- `loop-review`: the reviewer's findings are posted on their lines; a blocking one fails the round.
- `loop-verify`: a feature that does not work fails the round; each feature tried is in the report.
- `loop-fix`: the worker is told what failed.
- `loop-decision`: after three failed rounds in a row a person chooses between more rounds and accepting.
- `loop-ready`: a passed round turns both statuses green and the draft ready; a clean rebase keeps the verdict.
- `loop-upkeep`: the first use of a repo's driver adds a weekly rule under Automation.

## How to get to it (user POV)

- Turn it on: a Project's Settings, Merging, "Run a round on each push".
- Follow it: a pull request's page, the Review loop panel, whose links open the reviewer and the verifier.
- Answer it: the Inbox, or the Project's Decisions tab.
- On GitHub: the pull request's comments, reviews, statuses and draft mark.

## Driving it with quark-verify

Preconditions: tmux 3.2+, jq, git, curl and node.

- **All of it:** `quark-verify journey review-loop`. It launches quarkd's native engine with the fake harness and a fake GitHub (`bin/fake-gh`, in place of `gh`), and takes one pull request through a failed check, a blocked review, a broken feature, the decision, a passed round and a rebase. Every check prints PASS or FAIL. Screenshots, GitHub's log (`github.jsonl`) and the events land in the run's `evidence/review-loop/`.
- **By hand after it:** add `--keep`, then drive the run as [the skill](../SKILL.md) says. To push as the worker, commit in its worktree under `<run>/instance/treehouse`.

## Gotchas

- The agents are no LLMs: the journey pushes the worker's commits and gives the reviewer's and verifier's answers. It proves the loop, not how well an agent reviews.
- `bin/fake-gh` answers only what quarkd asks `gh` today and fails loudly on anything else. When `crates/quarkd/src/forge.rs` asks for something new, add it there.
- It refuses a review that asks for changes, as GitHub does for one's own pull request, so reviews arrive as comments.
- `QUARK_REVIEW_LOOP_SECS` is 2 in the journey. The head of a pull request is still read every 30 seconds, which is most of the wait.
