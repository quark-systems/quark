# Verification and merge (slice 2)

`crates/quark-verify` is the native side of slice 2: the gates, rebase and re-verify, the red-main guardrail, and merge permission.
It implements `VerifyPipeline` and `MergeGuard` from `quark-core`, ported from firstmate's guardrail (`bin/fm-pr-merge.sh`, `bin/fm-spawn.sh` and `bin/fm-main-health-lib.sh`), and the native engine merges through it.

## The rules

`quark_verify::rules` holds them as pure functions, shared by the native guard and the guarded merge:

1. A merge's head must contain the base branch's current tip. Otherwise rebase, verify the rebased head, and push it with `--force-with-lease`.
   Per Project, **Re-check before a merge** (`merge_recheck`) may be `same_files` instead of the default `always`: when the head is behind its base, the files the pull request changes (merge base to head) are compared with the files the base changed since that merge base, renames and deletions counting under their old and new paths on both sides, and a trial merge onto the base's newest commit is tried. No file in common and a clean trial merge, and the gates run on the head brought up to date with the tip (in scratch, without pushing); the original head merges only if they pass there, and only while main is clear or a person overrode the guardrail (a behind head's green run of a failing check proves nothing about the merged result). Its own checks must still be green on the original head. A file in common, a trial-merge conflict, a red or unreadable main, or anything that cannot be read falls back to `always`. Files in `merge_recheck_exempt` (default `CHANGELOG.md`, matched by exact path or file name) do not count as common when the trial merge is clean. The guard's freshness rule is replaced by this comparison, still requiring the base's tip to be the one compared. The merge log and the `verify.merged` record's `note` say in plain words which way was taken and why. What `same_files` gives up: a break that reaches main between different files is not caught by re-running the checks on the merged result before merging, so it is found by main's own checks afterwards, and several finished pull requests can merge before those finish. `Always` pays a round of checks on the merged result for every merge to avoid that.
2. When the Project declares gates, they must have passed on exactly that head.
3. While main is red, only a change whose own run of every failing check is green may merge, and new dispatch is paused except one fix-main task. Work already running continues.
4. Only a person overrides rule 3, by answering the red-main episode's one decision. The override covers exactly the failures named in the question, pinned to their commits; it ends when those failures are repaired, and another check failing stops merges and asks again. The same check failing again on a newer commit is the same failure, not a new one, unless a pass of it sits between the two failures: only then is it asked about again, pinned to the first failing commit after that pass.
5. A merge refuses when main's health can't be read; a dispatch goes ahead.

Main's health is read from its tip: the newest run of each check and every commit status. A name counts once, with its newest runs and all its statuses judged together — any failure makes the name red, and the history walk uses the same judgment — so a passing run does not hide a failing status of the same name. A failure, timeout, startup failure or required action is red; cancelled, neutral, skipped and stale are not. Otherwise anything running is pending, any checks are green, and no checks at all count as green. Quark's own `quark/review` and `quark/verify` statuses are left out: they are its verdict on a pull request, not the repository's checks.
An episode opens on the first red read. A failing check counts as repaired only when the same check has passed on a later commit: from the tip back along first parents (at most 50 commits), the newest run of that check that says anything decides — a pass repairs it, a failure keeps it failing on that newer commit, and a missing, skipped, neutral, cancelled or still-running run says nothing and the walk goes to the next older commit. What cannot be read stays failing, and a green tip with no run of the failing check does not repair it. A cancelled tip opens no episode and does not keep a repaired one alive. An episode closes when every failing check is repaired.
Before a person is asked, main is read afresh; the question names each failing check, the commit it failed on (short sha, title and time), and whether main has moved on since. While the question is open, main is re-read at most every 30 seconds, and the question closes by itself on a repair, with no merge due. When a new failure replaces a filed or answered decision, the new set's decision is filed in the same event, so a base-only read asks again without a merge attempt. Finished, all-passing runs are remembered per commit (bound 256), so a repeat read of a green main costs the tip and its checks (two forge calls); failed or cancelled runs are re-read, so a re-run on the same commit can repair it, and a cached list with no run of the walked check is trusted for only five minutes, after which it is read again in case the check was created on that commit.

### Refusals that end on their own

A refused merge says whether the same merge can go through later with no one acting on the pull request (`Outcome::Refused { retry }`, `EngineError::MergeRefused` in quarkd):

- **Rebased and pushed.** The head lacked the base's tip, the gates passed on the rebased head, and that head waits for the forge's checks.
- **Checks still running** on the head.
- **Main moved** while the gates ran (`stale_head`).
- **A forge read failed** (`head_unreadable`, `main_unknown`). The guard reads the forge for main's tip, main's checks and whether the head contains that tip; it never reads the clone for this. It reads up to three times, two seconds apart, before it refuses, and the refusal names the read that failed and the forge's error.

Every other refusal (failed gates or checks, a conflict, a closed pull request) stays until the worker or a person acts. A read or write that fails before the rules run, such as a `gh` call or a fetch of the base branch into the clone, is an error, not a refusal. A refusal only because the base branch is failing is the one exception: the guard still refuses while the base is red, but standing approval tries the head again by itself.

Standing approval (the PR center) tries a head once and logs a lasting refusal as a warning. A refusal that ends on its own, and a failed read or write, is logged as information and the head is tried again: after a minute, doubling up to fifteen. From the third such try of one head each is logged as a warning, so trouble that does not pass is still reported. A rebased head is a new head, tried as soon as the forge shows it mergeable and green. A head refused only because its base branch was failing is tried again on the same backoff, but a repeat first asks only how the base stands: the guard's own reading of the base branch's tip and checks (two forge reads when main is green, plus one read of each new commit on the way back to a still-failing check when it is red, cached afterwards; no fetch, gates, rebase or push), asked once per Project, repo and base branch in a pass, so ten waiting heads cost one question. The merge runs only when every failing check has passed on a later commit or a person overrode the guardrail for exactly those failures; an unreadable base counts as still failing and is asked again later. A first try of a new head is not gated, so a change that itself turns the base green still gets through while the base is red. A try that still finds the base red is refused again, and the wait goes on, logged as information however long it lasts. Several heads waiting on the same base merge one after another, as the passes already run one merge at a time. The wait keeps its `since` while the base stays red and goes when the head merges.

**Merges the user asks for.** The user can ask the coordinator to merge a pull request; it calls `merge_pull_request` with the user's words. Quark records the ask only when those words are in a message the user sent the coordinator in the last day, or in their answer to a decision that names the pull request; Quark's own notes, and decisions the coordinator or a rule answered, do not count. The PR center then merges it through the same guarded merge, retries and backoff as standing approval, but like a person's Merge click: standing approval need not be on, and no cooldown, review or unanswered message holds it. The ask covers the head it was made for and the same change on a newer head (one Quark brought up to date, or one with the same content id). A different change ends it, as does a refusal that lasts, and the coordinator is woken with why; a conflict its worker was asked to resolve keeps it, so the resolved head is merged or shown to the user; the same ask cannot be used again for a different change. The one exception is a change made after the worker was asked to resolve a conflict on the head the ask covered: the coordinator looks at it and goes on with the same ask by naming that head. `cancel` calls it off.

**Conflicts.** When a branch's commits do not replay onto the base one by one but its content merges cleanly (a later commit, or a merge of the base into the branch, settled the conflict), Quark merges the base into the branch and goes on; the forge calls such a pull request mergeable. For a pull request that lands by a rebase merge the forge replays the commits and would fail the same way, so there Quark makes the merged content one commit on the base's tip, with the branch's commit messages and the newest commit's author, and pushes that with a lease. A conflict that is left is sent to the pull request's worker to resolve, once per head, whoever asked for the merge, and the refusal says whether a worker was asked. The worker is told to merge the base in and push, not to rebase: agents may be denied a force-push (the Kiro agent on Quark Cloud is).

**Held merges.** An automatic merge waits while its worker still has a message from the coordinator or a person that it has not answered (delivered or read, but not answered), or local commits past the pull request's head. On a worker host the worktree is checked through the host's relay (`quark-relay worktree`, read-only and time-bounded, compared by content the same way). The PR center asks on every refresh (open and draft pull requests), and the supervisor decides whether it costs a call: only while the host is connected, the worker's turn is over, and no trusted answer is kept for this head, so the last answer for a task and head is usually kept before checks turn green; a kept answer is used only while the host is away, a kept clean answer only when the worker's turn was over both before and after the ask, and a kept answer with commits still holds. With no usable kept answer — an older relay, a restart, a lost link, or git on the host that cannot say — the merge holds for at most the thirty-minute report limit, then the coordinator is told once that the check was not made and the merge goes on; only this "host could not be asked" hold ends that way, and leftovers after a merge end the same way without a second report. Commits are compared by content, not by id: Quark's own rebase of the branch, and a squash merge, count as nothing, while a commit made after the head, or a conflict resolution that changed content, holds. Quark records each rebase it pushes (old head to new head, in `pr_rebases`, before the push), so a worktree still on the old head — or on an ancestor of it — counts as nothing even when the base moved neighbouring lines and patch-ids and trial merges no longer settle it; a commit made on top of the old head still holds. Commits on the base branch (as last fetched from the forge's remote-tracking ref) never count, before or after a merge; a commit only on a local branch of that name still does. When the base or a recorded head cannot be read, the check is "unknown", never "nothing left". A check that cannot be made — messages or the worktree cannot be read, or the head cannot be fetched — also waits, and says so, instead of assuming nothing is there. Uncommitted changes are mentioned to the coordinator once per head but do not hold. Quark's own automatic messages about checks, conflicts or review comments do not hold a merge once the head is green and mergeable. A hold lasting thirty minutes tells the coordinator once what holds the merge, and the merge still waits. A person's own Merge click is never held. An unanswered-message hold ends when the worker can no longer answer — the task finished, failed or was cancelled, or its worktree was released — as judged by the worker's real state, not by the steers still listed for it; a generation that has exited still counts while recovery may bring a worker back. The coordinator is told once which messages were never answered.

**Leftovers.** If a pull request lands anyway — a person merged it, or it merged on the forge — while a message or commits are left, the task is not completed: its worker and branch stay, the leftovers are recorded on the pull request, and the coordinator is told which messages and which commits were left, so nothing the worker was asked to do is lost with the merge. Only messages sent before the merge count as left behind by it; a message sent afterwards is about later work. A merged pull request is told at once, with no leftovers named or recorded, while another pull request of the task is still open: its messages are about that work, and the task finishes only when the last one lands, with real leftovers reported then. The store remembers which merges the engine was told of, so a restart does not tell them again; pull requests already merged before that record existed are marked, and are told with no leftovers named once their task lands. The leftovers clear once the messages are answered (or unanswerable, with the coordinator told once), and the commits have landed or been pushed (a follow-up pull request counts), or when the task is cancelled; only then does the task finish and its issue close. Uncommitted changes never count as leftovers. If a leftover can no longer be told at all — the worktree is gone or the head will not fetch — it clears after the thirty-minute report limit, with the coordinator told once, so no task waits for good. A merge that has already landed is told to the coordinator as merged, never as a held merge.

### Why an automatic merge waits

With Merge when green on, a green pull request merges by itself. A
Project may set a cooldown in minutes (0, the default, turns it off):
standing approval then waits until the pull request has been out of
draft, on one head, for that long, so a review that starts when the
pull request turns green can answer before the merge. A new push
restarts the cooldown; a rebase Quark itself did to merge keeps the
epoch, so it cannot keep a pull request waiting for ever. The named
reviewer, if the Project sets one, ends the cooldown early with a
review on the current head or a thumbs up given after the head was
pushed; a silent reviewer never blocks beyond the cooldown. A review
comment on the current head that is still unanswered holds past the
cooldown until the worker answers it, and reaches the worker the way
review comments do today (a changes-requested review, or a person's
comment; a bot's plain comment does not). The epoch is stored on each
forge read, so a quarkd restart neither loses nor restarts it, and a
person's own merge is never held. When it does not, the pull request's row in the PR list and its page say in plain
words that automatic merging is waiting, what waits, and since when — an
unanswered message to the worker, commits the worker has not pushed, a
check that could not be made, the last try ending without a merge, a base
branch that is failing (tried again once it passes), or GitHub limiting
requests. A refusal is not called a wait: it says Quark can't merge this
by itself and won't try the same commits again.

**The approved head.** A pull request Quark has seen as a draft
remembers the head it was marked ready at. Standing approval
merges that head, a head with the same change (a rebase, told
apart by the same content id the review rounds compare, or a
head Quark itself rebased from the approved head), or a head
the coordinator releases with `release_merge` naming the
head — a release makes that head the approved head itself, so
a rebase Quark does from it merges too. It holds a different
change pushed afterwards (`approved_head_changed`), or a head
Quark cannot compare with the approved one
(`approved_head_unknown`: GitHub did not answer, the diff was
too large, or the approved head could not be told). The hold
never lets go on its own: the wait is recorded, the
coordinator is told once for that head, at once and across
restarts, with the old and new heads, the commit count and
the files with their line counts (from the common commit, so
after an amended or rebased push they are the pull request's
whole change since then, not only what is new), and the merge
waits until the coordinator releases the new head, the pull
request goes back to draft and is marked ready again, or a
person merges by hand. A pull request never seen as a draft
keeps today's behaviour, and going back to draft and ready
again makes the head at the second marking the approved one.
If Quark only sees the ready pull request after the marking
(quarkd was down, or the poll was slow) and the head moved in
between, the store writes the approval unknown first, and
the push time of the head (from the branch's activity, not the
commit's committer date) is compared with the last
`ready_for_review` event: only a push strictly before the
marking becomes an approval, while a later push, the same
second, no answer or an error leaves it unknown and held —
the limit of what GitHub can tell after the fact. The guarded
merge refuses when the pull request is on a different head
than the one the merge was decided on, and a head that moves
between the decision and the merge is refused ("a new commit
was pushed; look at it and merge again"), read again so the
app shows the new head, and re-decided on the new head.

The wait is carried by the API as an optional `merge_wait` on the pull
request: a machine-readable `kind`, the plain-words `text`, and `since`
(and `until` when GitHub is limiting requests). Older apps ignore it;
an app that does not know a kind still shows the text. The daemon
records the wait, with its start, in the database, so
it survives a restart and a long hold is not reported to the coordinator
a second time. It goes when the hold ends, the head changes, or the pull
request merges or closes. Merging by hand is unaffected: the note never
disables the merge button. Checks that are running, failing or
cancelled, drafts, conflicts and requested reviews are already shown on
their own and are not repeated as merge waits.

### Landing on the default branch

A merge counts as landed only when its change reaches the repository's default branch, which the PR center reads from the forge. A pull request stacked on another branch lands when that branch's own pull request merges into the default branch at or after it. Until then its task stays open and nothing tells the coordinator it merged.

- **Stranded.** It merged after its base branch's pull request had already merged, or no pull request of that branch remains open. The PR center records `verify.stranded` once, which wakes the coordinator to land the change on the default branch.
- **Before merge.** The worker is told once to retarget an open pull request whose base branch's pull request already merged. Quark's merge refuses it (`off_default_branch`), and standing approval merges only pull requests based on the default branch.
- **Unknown default branch.** A row whose default branch was never read counts as landed, as before.

### Merging into other branches

Each repository of a Project has a switch, off by default, that lets its pull requests merge into the branch they are based on instead of only its default branch (quark#373): an integration branch, `release/*`, `1.x`. Turn it on in the Project's Settings under Merging into other branches, or with `PATCH /v1/projects/{id}` and `{"merge_targets": {"any_branch": ["owner/repo"]}}`. `GET /v1/projects/{id}/merge-targets` lists the repos by forge path; a local folder's path comes from its workspace clone's `origin`.

- **On.** A pull request merges into its base through the same guarded merge: rebased onto that branch, its gates re-run, and the guardrail keeps *that* branch green. Merged there, it has landed: its task is done and its issue closes. Standing approval merges it like any other.
- **Off.** One based elsewhere is refused (`off_default_branch`), and the message says the switch allows it.
- **Stacks.** A branch that a task's pull request is on is still a stack, so the one above waits for it and is then told to move onto the branch the one below merged into. A pull request no task owns, such as an integration branch's promotion pull request to `main`, does not make its branch a stack.
- **Notices.** `verify.merged` carries `base`, and the coordinator's merge notice names the branch, so a merge into an integration branch is never read as one into `main`. Guard messages and the red-branch decision name the branch too.
- **Switching off** is refused (`targets_in_use`) while the repo has open pull requests into other branches; change their base or close them first.
- Mirrored for the PR center's queries as a `*` row in the `merge_targets` table; the Project keeps the setting.

### Several pull requests per task

A task can open more than one pull request, such as a stack where each is based on the branch of the one below. The worker names every one in `done` (the MCP tool's `pull_requests`, or every URL in a status file's `done:` line), bottom first. Each becomes an `InReview` transition, the engine's task keeps all of them (`TaskRecord::pull_requests`), and quarkd keeps every one it was ever told in `task_pull_requests`, so the PR center tracks each and links it to the task.

- **Bottom up.** Quark's merge refuses a pull request stacked on another that is still open (`stacked`); merge the one below first. Once it merges, the worker is told to retarget the next one (above), and it merges from the default branch like any other. Standing approval already merges only pull requests based on the default branch, so it works up the stack on its own.
- **Done when all land.** Merging one of a task's pull requests completes the task only when none of its others is still open. quarkd moves the task to done once every one of its pull requests landed or was closed, and at least one landed, so a linked issue closes only then (its note lists every pull request).

## The review loop

`crates/quarkd/src/review_loop` judges each push to a task's pull request before anyone merges it. It is off until a Project turns it on, in Settings under Merging or in `project.yaml`:

```yaml
verification:
  loop:
    enabled: true
    post_to_pr: true
    draft: true
    max_rounds: 3                    # or always_escalate, which is 1
    review:
      enabled: true
      reviewer: { harness: codex }   # leave out for one of the Project's own agents
      cross_model: true
      block_on: [blocking]           # add `suggestion` to fail on every finding
      rules: review-rules.md         # a file in the Project repo
    verify:
      enabled: true
      verifier: { harness: claude }  # leave out for one of the Project's own agents
```

Everything but `enabled` shows its default, except `reviewer`, `rules` and `verifier`, which are unset.

A source's own `verification.loop` overrides it field by field. Every 30 seconds (`QUARK_REVIEW_LOOP_SECS`) quarkd looks for open pull requests whose task is in review and whose head has no verdict, and runs at most two rounds at once. A round:

1. makes the pull request a draft (`draft`) and sets the `quark/verify` and `quark/review` statuses to pending;
2. runs the repo's gates on exactly that head, without rebasing it;
3. when they pass, has another agent review the change (`review`, below);
4. when that passes, has an agent use the app through the repo's verification drivers (`verify`, below);
5. posts the review, a report comment with the end of each failed log, what was tried and the statuses (`post_to_pr`), and records `verify.round`;
6. marks the pull request ready when it passed, else sends the worker what failed, until `max_rounds` rounds failed in a row. Its next push gets the next round.

- **Rebases.** A head that makes the same change as one that passed, whatever its line numbers, keeps that verdict and runs nothing. Whitespace counts as a change. A rebase that resolved a conflict changes the diff, so it gets a round of its own.
- **Rounds that cannot run** (the clone cannot fetch, say) blame nobody: the status is `error`, the worker is not told, and the head is tried again after 5, 10 and 15 minutes.
- **Merging.** Standing approval waits for a round on the head that passed or was accepted. A person can still merge without one; the app asks twice, and Quark marks the draft ready first. The merge runs the gates again on the head it merges.
- **Holdout tests.** The report and the message name only each category and whether it passed.
- **Logs** in a report go through the redactor, and only their end is quoted. They are as public as the pull request.
- **One at a time.** A task has one round running at a time. A push meanwhile gets its round after that.
- A passed draft that GitHub does not mark ready is tried again until it does.
- Turning the loop off marks the drafts it made ready.

### When a person decides

A person gets one decision about a pull request, with its rounds and what blocks the last one, when:

- **the worker had its tries**: `max_rounds` rounds failed since one passed. The worker is not sent the last one. With 1 (or `always_escalate`) every failed round is asked about;
- **the worker disagrees**: it reports `disputed: <why>` instead of pushing, or reports done and five minutes later has pushed nothing.

`crates/quarkd/src/review_loop/escalate.rs` asks and acts on the answer. *Keep fixing*, or any answer in their own words, sends the worker what failed with those words, and the count starts over. *Accept it as it is* keeps the round's verdict but lets the change through: its statuses turn to success, a comment says a person accepted it (not who), the draft is marked ready, and a rebase that changes nothing keeps that. Without an answer nothing more happens to the pull request until someone pushes. The question closes by itself when a round passes, a newer round goes to the worker, the pull request is merged or closed, or the loop is turned off.

The Metrics tab counts how many rounds pull requests took to pass, and how many passed the first.

### The review

The reviewer is a task of its own, `review.<task>.<n>`, started through dispatch, so it runs under the Project's agents, accounts and worker hosts and leaves a transcript. Its worktree starts at the pull request's branch. It gets the task's brief, the commands that show the change, the Project's review rules and what the last review found, and it answers once with a summary and findings (the MCP tool `review`, or one line of JSON in its status file). Each finding is `blocking` or a `suggestion`, with a file and line where it has one.

- **Who reviews.** `reviewer` names the agent. Without it the Project's dispatch rules supply one: first the other candidates of the rule the author's agent is in, then the default's, then the rest. With `cross_model` another harness goes before another model of the author's, and the author's own agent is last. An agent with no account to run under is passed over.
- **What it can fail.** A finding whose severity is in `block_on` fails the round and goes to the worker. The others are only posted.
- **On the pull request** the findings are comments on their lines, in a review that asks for changes when one blocks. GitHub does not let an account ask for changes on its own pull request, so there it is a comment. Once a round passes, the change requests of earlier rounds are dismissed.
- **Not a worker.** A review task has the kind `review`, which `GET /v1/projects/{id}/tasks` leaves out. It wakes no coordinator, owns no pull request and asks no one anything: a question ends it. When it is over its worktree goes back, with whatever it changed thrown away.
- **No review** (no agent could start, it ended without one, or it took over an hour) makes the round one that could not run. So does a push or a merge while it reads.

### Using the app

A verification driver is a skill in the repo that says how to launch its app apart from anyone else's, use it, and clean up, with a map of its features. The verifier follows it: it picks the features the change can touch, uses each as a person would, and reports each as passed, failed or not tried, with files that show it (`crates/quarkd/src/review_loop/verify.rs`). One feature that failed fails the round. A driver can be for anything with a way in: a web, desktop or mobile app, a command line, a service, a Kubernetes operator, a data pipeline.

quarkd finds the skills named `.agents/skills/verify-*` at the pull request's head. A source declares them instead when it needs to say more:

```yaml
workspace:
  sources:
    - name: "app"
      url: "https://github.com/acme/app"
      verification:
        drivers:
          - surface: web                          # how the results name it
            skill: .agents/skills/verify-app
            scope: touched                        # or all: every feature in its map
            timeout_s: 1800                       # the default; at most an hour
```

- **No driver** skips the step (see [getting one](#getting-a-driver)). So does a change that touches nothing a person can use, and one whose every feature could not be tried. A skipped step does not fail a round.
- **The verifier** is a review task like the reviewer, one for each driver, one after the other. It gets the Project's secrets as every worker does, so sign-ins a driver needs go there.
- **Evidence.** The files it names are copied out of its worktree (40 at most, 10 MB each) and shown under Evidence as the gate `verify`, until the gates run again. Text in them goes through the redactor; pictures cannot.
- **It could not finish** (the app did not start, or time ran out): the round is one that could not run.

### Getting a driver

Quark ships two skills (`crates/quark-supervisor/skills`), both adapted from Cursor's and MIT licensed. `create-verification` writes a repo's driver and feature map, with a recipe for each surface; `maintain-verification` checks a driver against the app and fixes what moved. A coordinator starts a task with one by naming it as `skill` in `start_task`. Quark puts the skill's files beside the task's brief, on whichever host its worker runs, and the brief says where they are. So every harness can follow them, and nothing is added to the repo or to anyone's own skills.

- **A repo without a driver.** The first round that finds none leaves the coordinator a note, once for each repo, to start a `create-verification` task there. Its pull request adds the driver.
- **Upkeep.** The first round that uses a repo's driver adds a [trigger rule](triggers.md) that wakes the coordinator every week. It starts a `maintain-verification` task when something merged since the last one; that task opens one pull request at most. Change or remove the rule under Automation. It goes away when the loop or its `verify` step is turned off.
- **Coverage.** A driver's feature map says which scripted journeys cover each feature. The tasks list those with none as follow-ups, which the coordinator can file as issues.

## Pieces

| Type | Does |
|---|---|
| `NativePipeline` | Runs a Project's gates (`checks`, `journeys`, `holdout`, from the Project workspace's `config/gates.json`, schema `quark.gates.v1`, or the older `fm.gates.v1`) on a head in a scratch worktree. `rebase_and_reverify` rebases onto `<remote>/<base>` first and reports a conflict instead of a verdict. The guarded merge picks the remote whose URL is the pull request's repo, else `origin`, and refuses a remote that lacks the forge's tip; when the tip is missing because the fetch failed, that is an error naming the fetch. It pushes the rebased head only when `push_rebased` is set. Holdout summaries name only the category and whether it passed. |
| `NativeGuard` | `main_health`, `may_merge` (`decide` for the rule that decided), `may_dispatch` over live GitHub reads through `gh`. A merge reads again after a failed read. Episodes are `verify.red_main` events and are rebuilt by `restore()`. The caller files the episode's decision for a person and reports it with `decision_filed`; the answer comes back through `answer`. |
| `GuardedMerge` | The native engine's merge: reads the pull request, runs `rebase_and_reverify` with `push_rebased`, requires the pull request's own checks green, asks `NativeGuard`, then merges exactly the verified head through the forge. A rebased head is pushed and refused until its checks run, except when the old head had no checks at all: then it merges the rebased head once the forge reports it. Also records standing approval. |

## Events

| Kind | Payload |
|---|---|
| `verify.red_main` | `EpisodeChange`: an episode opened, updated, closed, got its decision or its fix-main task |
| `verify.override` | `Override`: a person answered a decision |
| `verify.decision` | `GuardDecision`: one native merge or dispatch answer |
| `verify.merged` | `Merged`: a task's pull request merged; `outside` when it merged on the forge (a person, or its worker) and the PR center told the engine |
| `verify.stranded` | `Stranded`: a pull request merged into a branch other than the default, and nothing will carry its change there |
| `verify.standing_approval` | `StandingApproval`: green pull requests for a repo merge without asking, or stop doing so |

Logs from while slice 2 ran in shadow beside firstmate may also hold `verify.shadow` and `shadow.divergence` events; nothing reads them now.
