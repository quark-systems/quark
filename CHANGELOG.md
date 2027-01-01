# Changelog

Quark's notable changes, newest first. Versions follow [SemVer](https://semver.org); while
Quark is on 0.x, a minor version may change the `/v1` API or the `~/.quark` format, and
quarkd upgrades an older home on its first start (see
[Upgrading](docs/getting-started/build-from-source.md#upgrading)). Each release's GitHub
page lists every merged pull request.

## Unreleased

### Added

- A charter the memory curator proposes can now be changed before you accept it: edit its text yourself, or say what to change and have an agent revise it. A charter you have worked on stays waiting when the curator runs again.
- You can ask the coordinator to merge a pull request ("merge 436"). Quark checks that you really asked, brings the branch up to date, waits for its checks and merges it, and the coordinator is told if something stands in the way. If a worker has to rework the change to resolve a conflict, the coordinator checks the result and finishes the merge; for any other new change it asks you again.

### Fixed

- Approve and merge no longer stops on a pull request that GitHub can merge but whose commits do not replay onto the base branch one by one: Quark merges the base branch into it instead. In a repository that allows only rebase merges, where that would not help, the branch becomes one commit with the same content. When the change really conflicts, its worker is asked to resolve it, and the message says so.
- A worker asked to resolve a conflict, or to move a pull request onto the default branch, now merges that branch in and pushes normally. It was told to rebase and force-push, which Kiro on Quark Cloud is not allowed to do.
- A worker's header keeps room for its title and no longer draws the pull request link over the agent's name, in a narrow panel and in an expanded worker in a narrow window; there the work pane gives way so that the terminal stays usable.
- A worker's terminal that printed a large burst of output now keeps starting from a full screen instead of about 2 MB of raw output, so reopening it replays from the screen and opens more quickly, even when the burst ends while the terminal is quiet.
- A worker that exits by itself while its task waits in review is now started again by the next message. Before, the message was kept but nothing started the worker.
- A worker whose agent starts slowly, as on a worker host that just woke, no longer exits because its brief was typed over the agent's start-up question. Quark waits up to two minutes while the screen is blank or shows such a question.
- The log no longer says that a new worker host crashed when it replaces one of the same name, and now says when a worker in review could not be started again.

## 0.5.0-beta.6

This version is mostly about workers: messages and workers that hung now carry on, a queued task can be cancelled, and Quark records who or what started each agent. It also adds an audit log and changes how Quark Cloud deletes Clusters.

### Added

- A worker that reads a message and ends its turn without reporting done or asking is no longer parked silently: Quark nudges it, tells the coordinator, and holds a pull request merge until it reports. An OpenCode worker with a background command still running is not parked before the coordinator is told, since only OpenCode can say a command is still running. When such a worker is woken on this machine, it is told which background command was stopped with it.
- A worker in review that was lost while still working on a message is now started again by itself, with its conversation and the unanswered message, instead of being left parked with nobody to wake it.
- On a phone or a window narrower than 960px, the left list opens as a drawer from a button at the top left instead of taking room from the page; the Project tabs scroll sideways in one row, and the status bar, inbox header and ask box keep room to use.
- A worker's "Why this agent" tab now lists each start of its agent, and a Project's Settings each start of its coordinator: why it started, who started it and who is accountable, newest first. The API lists them for the whole Project. Agents and starts from before this change are not listed, and a later change of owner does not rewrite what was recorded.
- On a Quark used without sign-in, the same places now list when and why each agent was started (first start, relaunched, woken and so on), with the agent and model and no person. A single first start shows nothing.
- Projects and tasks now record what started them and who is accountable for them, as it was when they first started: the person who asked, or else the Project's owner, kept as a snapshot so a later change of owner does not rewrite history. A worker's view and a Project's Settings now show this. On a Quark without sign-in, a Project's Settings say "This computer", and a worker's view shows no line about it. Reviewers and verification drivers that Quark starts also say what started them and who is accountable: the person accountable for the task under review, or else the Project's owner. Settings say "Not known" for older Projects, and tasks show nothing then. No email is shown in the API.
- Quark now keeps a private audit log of who changed a secret — a Project secret, a Project credential, an account key or host token, or the classifier key — when it knows the person from a verified sign-in, in one format that also names who is accountable for each change: the person who asked, or else the Project's owner. Older records are carried over. No sign-in token is stored. It is kept in Quark's own database, so whoever can change that database can change the log.
- The audit log now also records when a person or a paired device first appears after 12 hours away, and refused sign-in attempts, at most once an hour per kind. No sign-in token is stored.
- The audit log now also records sign-ins and refused attempts that come through a gateway's signed identity note, in the same way as other sign-ins.
- On a Quark where nobody signs in, the audit log now names this computer as accountable for a change, as Projects and tasks do, unless the Project has an owner.
- Behind a gateway that signs in people itself, Quark can now know who is behind a request from a short-lived signed note the gateway adds, instead of only trusting the gateway. It is off by default and needs the gateway and each workspace to be set up together; nothing changes until both are.
- The audit log now also records when a Project is deleted, who deleted it and who owned it, so the removal of its secrets is no longer the only trace.
- The audit log can now be viewed, with filters and paging, and you can choose how long it is kept (one year by default, or everything); older entries are then deleted on their own. On Quark Cloud only administrators can do this; on any other Quark, everyone who has full access to it, paired devices included. A Quark that lets anyone in without a check does not show it.
- The audit log has a page of its own in the app, offered only to those who may read it; sign-in ids stay on that page.
- The audit log page now says when entries are missing for a reason other than deletion by age, between entries and at the start of the log.
- Creating or importing a Project as a person signed in through OIDC or a gateway now makes them its owner, so its tasks name them as accountable; it changes nothing about sign-ins, commit authors or permissions. Going back to 0.5.0-beta.5 with such a Project has one effect; see Upgrading below.
- Deleting a Cluster in Quark Cloud now says "deleted" only once the Quark Cluster has confirmed it is gone. Until then the Cluster shows as "Deleting", Quark Cloud keeps trying by itself, and the person can try again. Deleting an organisation waits for its last Cluster the same way. An instance administrator can remove a Cluster from Quark Cloud anyway when a gateway is gone for good. What Quark Clusters deleted with an earlier version may have left behind is not removed. When an administrator removes a Cluster whose gateway is gone, what it left in the cloud account stays there.
- Quark Cloud: administrators now see an alarm when a runtime can't be deleted.
- Quark Cloud now says publicly which sign-in parameters it supports, so apps can ask before they sign in.
- System health now says when a worker host has less than 10 GiB of disk space left, before new workers stop starting there (5 GiB) and before builds and saves fail.
- On Linux, a Quark-wide setting (off by default, with no switch in the app yet) now starts workers on this machine in a wrapper that gives each worker its own process list (its own PID namespace and fresh `/proc`) while files and network stay as they are. It stops accidents between workers, not a worker that means harm. A running worker keeps how it started; its next generation follows the setting. If the wrapper cannot be used on the machine, the worker starts as before and the reason is shown. If the wrapper fails to start because a disk or container was mounted at that moment, Quark tries again a few times, then starts without it and shows the reason. Workers on worker hosts and the coordinator are not wrapped. Inside a worker's own process list, `sudo`, commands meant to outlive the worker, finding or stopping other processes of the machine, and `systemd-run --user` do not work; see [Process-only isolation](docs/engine/process-only-isolation.md).
- On Linux, a program started in its own systemd scope gets its arguments exactly as written, so starts with an own process list no longer fail on some systems.
- Tasks now say how their current worker was started: with its own process list, without it because the setting is off, without it although the setting is on (with the reason), or not known. System health says once, for the machine, when running workers started without their own process list although the setting is on.
- A worker's page now says whether it started with its own process list and, when it started without one, why.
- On Linux, a Sandbox start that bubblewrap gives up on is tried again; when it cannot start, the launch fails and names the reason, and the Sandbox is checked again when a task needs it, without a restart.
- A pull request that was a draft and then marked ready no longer merges by itself after a new push changes it: Quark holds the merge, tells the coordinator what changed, and merges again once the coordinator releases the new head or the worker pushes the approved change back. A rebase of the same change still merges as before.
- Quark's servers and both of its edges now write request addresses to their logs without the part after the question mark.
- The menu bar app checks addresses and answers more strictly, and no longer follows an address that forwards to another one. It also says when it can't read the list of connections, instead of showing none.
- iPhone and iPad: the app checks addresses and answers more strictly, and no longer follows an address that forwards to another one.
- iPhone and iPad: a notification belongs to the connection it came from, and an answer goes only there.
- iPhone and iPad: the widgets show only connections that are signed in, and notifications are switched off when none is left.
- iPhone and iPad: a new person signing in at the same Quark Cloud starts with nothing left over from the person before, including messages they had not sent yet.

### Changed

- Workers are now told never to use `git stash` or `--autostash`, since all workers of one repository share one stash and one could take or drop another's work. They commit work in progress to their branch instead.
- OpenCode workers no longer have web search: Quark switches it off in the configuration it gives each worker, so the provider form that first use would open never appears. Your own OpenCode sessions keep web search, including a search service you set up yourself; only workers do without.
- A finished task's worktree is kept while a session of its worker, or a subagent of that session, is still running in it, and a report from a worker that had already ended no longer counts as the task's done. If such a session runs again in a server Quark did not start, Quark says so once, with the task and folder, and stops nothing.
- A new worker's access token now has its own form, so Quark can recognise it and strike it out in the text it cleans before storing, even without a `Bearer` in front of it. A worker already running keeps its old token until its next start.
- Click events sent to PostHog now carry only a short list of harmless element attributes; element ids, addresses, test labels and other attribute values are not sent.
- At the level `content`, clicks in the Quark Cloud console and on links, buttons, dropdowns and dialogs that name a person send no element text; at `usage`, element text is always masked.
- Dead clicks, web vitals and surveys are switched off in the app's usage analytics, and the telemetry documentation says so.
- Desktop sign-in asks Quark Cloud what it supports first, and a refused sign-in shows its reason after one try. Older Quark Clouds still work.
- The Quark Cloud console now shows a runtime that is being deleted as "Deleting", with the time of the last try once one has failed.
- Sign-in requests do not follow redirects.
- The sign-in page must be a web address.
- People are now matched by the service that signed them in as well as by their id. A Project's owner also records whether they run its work: an accountable-only owner no longer changes which sign-ins run it or who its commits are authored as, and every change of owner is kept in a private record.
- When the terminal service gives an unexpected reply, the error names only the kind of the reply.

### Fixed

- Cancelling a task that is still waiting in the queue now works: it leaves the queue, never starts, and shows as cancelled, instead of answering "not found". Steering or relaunching a queued task now says it has not started yet and what to do instead.
- Quark no longer types into a worker while OpenCode is asking it a question on screen: nudges and messages wait instead of picking a choice by accident, the coordinator is told the question with its choices and can answer it, OpenCode workers are told to ask through Quark instead of opening that menu, and a merge waits while a question is open. Form events survive a quarkd restart, a refused answer is reported so the coordinator can answer again, and a message held back in review is told without taking the task out of review.
- A worker in review that reported working on a new message, then its turn ended before it reported done, is no longer parked in silence. Quark first checks whether a background command of its current round may still be running; while one runs (or whether one runs cannot be told, such as an older worker host), it is left alone, and after two hours the coordinator is told instead of waiting for ever. With no background command, the fleet check nudges it once, then wakes the coordinator with what it last reported and whether its worktree has uncommitted changes, and only then is it parked — with a note saying it stopped before reporting done. Automatic merging also waits while the worker's newest report is working after its last done, so a green pull request on the old commit cannot merge without the new round's changes. Relaunching such a worker no longer forgets the round, and naming a pull request does not look like starting a new one; if the wake to the coordinator fails, Quark tries again instead of parking silently.
- A task in review whose worker has started work on a new steer now stays in review, with its note saying the worker is working on a new message, instead of looking stuck with the steer unanswered; the coordinator is told the same, with how long it has been. A worker that hangs on the message is found by the fleet check, a steer the worker never reacts to is still flagged, and merging still waits for the steer to be answered.
- An OpenCode worker whose own server stopped (its screen frozen, still looking alive) is now noticed within about half a minute and restarted on the same conversation, instead of messages being typed into a dead screen. If its conversation is claimed by another OpenCode server, Quark waits instead of starting a second worker in the same worktree; a claim that cannot be told apart from this worker's own last turn is held briefly first, and the coordinator is told only once it is proven live elsewhere.
- A worker that ends before its brief can be typed now fails with a reason naming the exit code and the last screen lines.
- A message left unanswered when a worker is replaced no longer blocks its pull request's automatic merge for good: the new worker gets the message again, and the merge waits only until the new worker answers it. A message handed to a replacement worker that reports done at once now stays answered, instead of being left unanswered and holding its pull request's merge.
- A subagent can no longer finish a worker's task by calling Quark's `done` tool (or its other tools) on the worker's token: for OpenCode and Claude Code, only the main session may use them (except the read-only `recall`), and every worker is told to make its subagents return their result instead of reporting themselves.
- A worker's access ends with its work: its token stops working once the task's work has landed, the task was cancelled or cleared, or the worker's session ended or was parked, with a short grace for its last reports and hooks.
- Bringing a worker back after a crash, a park, or an interrupted start runs in the background for that one task, so a slow or silent worker host holds up only its own workers; a message, cancel or relaunch for that task waits for it, and a timed-out `git` or `treehouse` command is stopped instead of going on in the background.
- Resuming an OpenCode worker no longer waits up to a minute for a session settle to stop before other tasks are looked at: stopping the settle (and restoring a session left on the dummy model) runs as a background job, and a pass that finds it still running puts that worker's start off to the next pass while other tasks carry on. A worker's start still never runs beside a settle of its session.
- On Linux, a worker started in the Sandbox no longer ends after about 10 seconds.
- A worker's terminal that printed a flood of output now keeps starting from a full screen instead of raw output when the flood ends right after a prune, so reopening it replays from the screen.
- An idle worker host from before disks is no longer kept for tasks whose conversations it doesn't have, or whose last turn Quark can't date. When Quark does keep one, its log names the tasks.
- A Quark Cluster's worker host is less likely to run out of memory during heavy builds. Quark ends a worker's largest command from 80% of the host's memory instead of 90%, because memory that ended processes used still counts for a while, and saves everyone's work from 70%.
- When a finished task's issue still has open child issues, Quark now waits for them and closes it after the last one closes, instead of trying a close that Beads refuses every few minutes.
- Main is no longer called red hours after a failing check has passed on a later commit, and a person's "merge anyway" now covers only the failures named, so a new failure asks again.
- Every open window starts afresh when the sign-in for its connection changes in the app; typed drafts are kept. A page on Quark Cloud reloads when its sign-in changes or ends in another tab. A page served by a Quark itself does the same when another tab signs in with a different code.
- One Escape is enough again to close a dialog, a side drawer, Quick ask or the left list's drawer right after a list of choices, a menu or another dialog over it was closed.
- Reading the stored events now skips types this version does not know and keeps going. So going back to a Quark with this change after a newer one stored an event of a new type no longer breaks the event stream.
- Usage analytics no longer send ids in page addresses at either level, or a person's name in a Copy button's label at `content`; values shown once (secrets, one-time links and sign-in codes) are left out at both levels, and session replay is off. Host names other than local ones are no longer sent either.
- Every worker is told to stop only processes it started itself, by the process id it saved, never by name, and never to print or search a process's environment, which holds access tokens.
- The locked `pin-project-lite` and `async-executor` versions are no longer ones their authors withdrew over memory-safety bugs.
- Deleting a Project now also removes its secrets from the Quark Cluster, so they do not stay behind after the Project is gone. If the Quark Cluster cannot be reached, the Project stays archived and deleting it again finishes the removal. Quark now also cleans up secrets of Projects deleted earlier, and deleting a Quark Cluster finishes completely, its Projects' secrets included, also when it is interrupted half-way.
- After a Quark Cluster was restored to an earlier point, an open conversation or worker transcript did not load again until the page was reloaded. It now does.
- The iPhone and iPad app no longer shows its sign-in screen, with every connection gone, after a notification started it while the device was locked. Signing in there also replaced the other connections.

### Upgrading

- This version adds database migrations. quarkd applies them itself on its first start; take a backup before a manual update.
- After the update, restart Quark and relaunch workers that were started before the update, so they run with the new version too.
- The iPhone and iPad app is released separately; the entries that name it apply once its next version is out.
- Self-hosted Quark Cloud: update the gateway together with the control plane, as `scripts/eks.py deploy` does, and delete no Cluster or organisation while the update runs. What an older version does with one that is being deleted is described in [the control plane's page](docs/engine/remote-control-plane.md).
- Going back to 0.5.0-beta.5 works: it skips entries it does not know and logs a warning for them, and a question that was closed without an answer may show as open again. It also brings back the faults repaired here, so we advise staying on this version.
- On a self-hosted Quark with company or gateway sign-in, going back has one more effect, for Projects created or imported while this version ran: the older version puts the new owner's name on tracker issues, and the tracker may be public, and inside Quark it shows their sign-in id. Nobody gains rights. Restoring the backup from before the update avoids this, but takes away everything done since.

### Known issues

- A finished worker of an agent other than OpenCode is parked after 10 minutes without a change on its screen, and a command it still runs in the background is stopped with it; a message wakes the worker. `QUARK_PARK_AFTER_SECS` sets the delay in seconds, and 0 turns it off. For OpenCode this is repaired in this version.
- In a narrow window or panel, also for an expanded worker, a worker's header can squeeze its title and draw the "pull request" link over the agent's name.
- On a phone, an expanded worker shows two squeezed columns; "Show the coordinator" gets out of it.
- A worker that gets a new message after it reported done without a pull request can be stopped in the middle of its work, without a notice; relaunch the task instead.
- After a very large burst of output a terminal can open more slowly until it prints again.
- Behind your own sign-in gateway, an open page does not notice yet when somebody else signs in there; reload the page after a change of person.

## 0.5.0-beta.5

### Added

- Dependabot checks the Rust dependencies (both `Cargo.lock` files) and the app's npm dependencies weekly, grouping minor and patch updates into one pull request per manifest, leaving major updates out and waiting seven days after a release before proposing it. Security updates are not held back by this.
- A Project can wait out a cooldown in minutes after a pull request leaves draft, with its head unchanged, before Quark merges it by itself, so a review that starts when the pull request turns green can come back before the merge. 0 (the default) turns it off. A named reviewer’s answer on the current head ends the wait early, and a review comment still unanswered holds it. Your own merge is never held by it.
- On a Quark Cluster, worker hosts can keep their files on disks of their own (`worker_host_disk_gib`), so clones, builds and
  conversations outlive a crash. A host from before is replaced once it is idle with nothing on it that is only there.

### Changed

- The desktop app and its build tools are on newer versions of the libraries they already use, with no change to how Quark works.
- Updated the main Rust dependencies to newer versions that had been out for at least a week, keeping the same set as Dependabot's grouped update but holding back two packages that were too new. The minimum Rust version needed is now 1.89.

### Fixed

- A Codex coordinator's conversation no longer follows one-off Codex runs that Quark starts itself, such as the memory curator's. Their instructions, tool output and JSON showed up in the transcript, and the coordinator's own replies stopped appearing. An affected conversation repairs itself the first time this version reads it; the replies it had missed are added at the end, so one can sit below a later message.
- When the terminal's code fails to load once, Quark now tries again by itself in browsers built on WebKit too, instead of waiting for you to press Retry. This was checked in WebKit on Linux, not in Safari itself.
- HTML comments in Markdown are recognised more simply; text between two comments now shows.
- quarkd no longer bundles the `rsa` crate: sign-in tokens are now checked with AWS-LC, a C library quarkd now compiles for itself (it previously used the `ring` library for its encrypted connections). The accepted token types are unchanged, but sign-in tokens signed with RSA keys smaller than 2048 bits, or larger than 8192 bits, are no longer accepted.
- A pull request that merged while its worker host cannot be reached is reported to the coordinator once instead of about every pass, also when its task was cancelled, and its task finishes. If the host comes back with commits that were never pushed, its worktree is kept.
- quarkd no longer logs "reading status file … No such file" every few seconds for each worker on a connected worker host that never wrote a status file.
- Workers start again on a worker host that is still on an older release than the rest of the runtime, as when its upgrade failed. Every start there failed with "unknown field `fatal_patterns`". OpenCode workers still need the host upgraded.
- A worker on a worker host now shows whether its work is pushed, as one on this computer does, instead of always looking unasked.
- A pull request waiting on automatic merge keeps the reason it was last refused through a temporary hold, and shows its age in relative time with the exact time on hover, counting up on an idle page.
- A pull request waiting on automatic merge now says GitHub is limiting requests even when that limit stopped its last read.
- An OpenCode worker on a worker host whose configuration variables clash now says to fix them on that host.
- A worker's report after its status file is cut short counts again instead of being ignored.
- A finished, cancelled or relaunched OpenCode worker no longer starts working again when someone opens OpenCode on the host: Quark now settles the worker's session, so OpenCode does not resume it on its own. This covers built-in providers too, by switching the settle run to a dummy provider and back.
- The same settling now happens for OpenCode workers on a separate worker host: its relay settles the session in that host's own OpenCode database, so opening OpenCode there no longer resumes finished workers. Quark tries again when a host is offline. A host with an older relay is left as it was until its relay is updated.
- On EKS, `eks.py deploy` refuses a commit that would replace Substrate's workers under running worker hosts, and points to `eks.py up`, which upgrades Substrate in order.

## 0.5.0-beta.4



### Added

- A pull request whose automatic merge is waiting now says so in the PR list and on its page, with what waits and since when.
- A pull request whose automatic merge waits only because its base branch is failing is tried again by itself once the base passes.
- Quark Cloud's container images are now built once a night for `main` (plus `v*` releases, `hotfix/**` branches
  and hand-started runs) instead of on every push. Deploying a commit of `main` that has no images yet now
  stops at once and says to start the Images workflow by hand on `main` (about 20 minutes) or deploy the
  newest commit that already has images.
- New workers wait when this machine is overloaded: on Linux, memory and disk stall pressure (`/proc/pressure`) and free memory hold new placements until the pressure eases, and the waiting task and system health say why and that it will start by itself. **Start anyway** in Dispatch lifts the hold for 15 minutes. A machine-wide **Workers at once** limit, across every project, sits beside the per-project one.
- Quark now says when the previous run was killed for memory (systemd's `oom-kill`, recorded by the service's `ExecStopPost` before a restart) or stopped unexpectedly, and which workers were restarted. Clean restarts and updates are not reported as crashes. The notice can be dismissed and ends by itself after a day.
- A per-Project **Re-check before a merge** setting: with **Only when main changed the same files**, a finished pull request whose base has moved on merges on the checks it already passed when main changed no file it changes, instead of always being brought up to date and checked again. `CHANGELOG.md` (and any file left out in the setting) does not count as the same file when it merges cleanly. `Always` stays the default.
- Groundwork for the iPhone and iPad app: a message or an answer sent again after a lost connection arrives once, and one
  sent to a sleeping Quark Cloud runtime can wait for it to wake.
- Quark Cloud on Kubernetes keeps a running copy of each runtime's state in object storage. A runtime that crashes comes
  back as it was up to about a minute before, instead of as its last snapshot, which could be hours old. On EKS it needs
  a `terraform apply`, a deploy and an upgrade of the runtimes.
  [What is copied, and what a crash can still cost](docs/engine/remote-core.md#durability-d-b).
- An iPhone and iPad app, to build from source for now (`ios/`): sign in to Quark Cloud, or connect to a Quark at its
  own address, such as one on your Tailscale network. See your projects, answer what needs you, talk to coordinators and
  follow workers. Looking never wakes a sleeping Quark; answering does.
  A PR with a failed check opens with its checks and a button that asks its worker to fix it; a stopped worker can be
  relaunched. Conversations show what was said, with the work between folded into a line and what the engine sent,
  background jobs, decisions, memories, artifacts and started workers as cards.
- Notifications on iPhone and iPad: decisions, stopped workers and finished work reach your device while the app is
  closed, and you can answer a decision from the lock screen. Your Quark seals each one for that device, so neither
  Quark Cloud nor Apple can read it. A Quark Cloud needs an Apple push key to send them:
  [Notifications on iPhone and iPad](docs/engine/push.md).
- A Quark you connect to at its own address can notify your iPhone and iPad too, with an Apple push key of its own
  (`quarkd --apns-key-file`). It sends straight to Apple, sealed for your device, with no Quark Cloud:
  [A Quark at its own address](docs/engine/push.md#a-quark-at-its-own-address).
- Widgets on iPhone and iPad: Needs you for the Home Screen and the Lock Screen, and Projects. Tapping one opens what it
  shows. They show what the app or a notification last brought, and say from when once that is an hour old.
- OpenCode workers get Quark's tools, so they report, ask questions and finish as other workers do, and Quark knows when
  they are working and when they are idle. Quark adds the tools for each launch and leaves your OpenCode config and
  permission rules as they are. Checked with OpenCode 2.6.7.
- OpenCode workers that ask for permission — before reading a `.env` file, by default — are asked in the app, with the
  same choices OpenCode offers, and the answer goes back through Quark's plugin. Steering waits while one is open, and
  an answer given in the worker's terminal closes it too. If the plugin did not load, the prompt stays in the terminal.
- A dispatch rule can run an OpenCode worker at a model variant, such as `genesis/glimmer#xhigh` for complex work: its
  `effort` (`low`, `medium`, `high` or `xhigh`) is named after `#` in the model Quark starts, and a rule naming another
  effort is refused when it is saved and again before a launch. A rule with no effort starts the plain model, as before.
  Checked with OpenCode 2.6.7.
- OpenCode workers resume their own conversation after a crash, stop or parking, by the session id Quark gave it, on the
  model it was given, instead of starting over and losing their context. If the session is gone, they start a new
  conversation and the log says so.
- OpenCode workers on worker hosts resume, park and wake the same way: the host's relay checks its own OpenCode
  database, read-only and with a time limit, for the exact session id. If it cannot prove the id is still there —
  gone, unreadable, an older relay, or a lost connection — the worker starts a new conversation and is not parked,
  so it never resumes a wrong or empty conversation.
- Workers on worker hosts get the same unpushed-work check as local ones: the host's relay answers, read-only and
  with a time limit, what the task's worktree holds that is not pushed, and an automatic merge is held for commits
  past the pull request's head there the same way. An older relay, a sleeping host or a lost connection never blocks
  finishing or merging for good — Quark says the check was not made instead of reading "could not ask" as "nothing
  there", and never wakes a sleeping host only to ask.
- A classifier key can now be saved, replaced and removed from the rule editor, or through `PUT`/`DELETE /v1/classifier-key`, into Quark's own secret store on Linux (and the Keychain on macOS). The editor shows only that a key is saved, never its value, and the key is bound to the provider and server it was saved for, so changing either asks for it again.
- A saved classifier key now carries its binding in the same store value as the key, checked on macOS's `security` read as well as on Linux, so a saved key can no longer be sent to a server it was not saved for, and a failed or interrupted save never leaves a key without its binding.
- A project secret is now an environment variable with its real value by default, which is where command line tools and libraries look for keys. **Added at the edge** stays as the safer choice for tools that send their key in a header, and an admin can allow only that. Worker and coordinator screens hide the values, and anything shaped like a known key.
- Quark on Kubernetes runs on Substrate 1.1.0, and an existing deployment is upgraded one component at a time.
- Quark Cloud on EKS: Terraform sets how many worker hosts each runtime gets (`cluster_worker_hosts`) and how often a runtime is snapshotted (`cluster_snapshot_every`, `0` for off).

### Security

- **Your own Quark now asks each device to sign in.** A `quarkd` started with
  `--hosted-listen` and nothing that checks its callers used to let in anyone
  who could reach it. Now each device signs in once with a code: run
  `quarkd pair` on the computer it runs on, and enter the code in the browser
  page, in the desktop app, on your iPhone or iPad, or in `quarkd connections add`. A signed-in device can
  let in another, with a code or a QR code. Connections and `quarkd devices`
  list the devices, and sign one out. **When you update:** every device is asked
  for a code once, so update the desktop app first: older ones, 0.5.0-beta.3
  included, can't enter it. QuarkBar uses the desktop app's sign-in, and now lists your
  Quarks at other addresses. An iPhone or iPad needs the app that comes with this
  version; ending its sign-in ends its notifications. `--hosted-allow-anyone-unsafe`
  checks nobody, and warns at every start. `--hosted-oidc-issuer` and
  `--hosted-trust-gateway` work as before, and a hosted core (`--role core`) is
  unaffected. See [Hosted listener](docs/engine/hosted-listener.md). Quark in a
  Kubernetes workspace can now save secrets, since its gateway checks every
  caller.
- A worker's access token no longer appears in the arguments of the `curl` its hooks run, where other processes on the machine could read it.
- Only the choice itself answers a worker's permission question: its number, its exact label or its short name. A longer sentence that mentions a choice is refused, so a refusal can't become a permission, and the coordinator can't answer "always" by itself.

### Fixed

- A worker host that can't be reached is no longer replaced while a worker's folder on it, brought back from an older save, holds changes that were never saved to GitHub.
- Take over leaves when the terminal is gone: a 404 on terminal input now shows that the terminal has ended and turns
  typing off, instead of keeping the Take over highlight and sending every further key into the dead route (quark#548).
- A large worker host on Quark Cloud no longer gets stuck going to sleep, for an upgrade or when idle, because its save took too long to upload. The upload now goes on in the background, a save that failed part-way is finished from the copy on its machine, and the host is not put back to an older save while the newer one is still uploading.
- Signing in to Quark Cloud tries once more when GitHub refuses to say who signed in, records GitHub's reason in the server's log, and shows a page to try again from instead of a raw error.
- A merged pull request is no longer reported again after each restart when Quark can't tell whether anything was left.
- An account's quota no longer goes back to an older reading when two readings overlapped.
- A `gh` sign-in kept only as a refreshable token in `hosts.yml` (gh 2.108, with no `oauth_token`) is now recognised as in the file, so Quark no longer warns about a possible system-keyring sign-in before every `gh` command or in place of a real 401/403/404 reason, and Copilot usage can use its unexpired access token.
- A message to a worker no longer shows as answered by a status-file report the worker wrote before the message was typed, even when Quark only read that report afterwards.
- Side chats answered by Kiro CLI work on machines whose Kiro settings name no engine, such as Quark Cloud runtimes. They failed with "Mode 'quark-side-chat' not found": Kiro's non-interactive default is its V2 engine, which cannot load the side chat's agent, so Quark now asks for V3.
- A cancelled check is no longer read as a failure. A pull request whose newest run of a check was cancelled before it finished now shows its own "cancelled" state, does not merge, and is told to the worker in plain words: the cancellation says nothing about the change, and the check can be run again (no push is asked for). A run cancelled because a newer push or a newer run of the same check overtook it no longer counts at all: the newest run decides. A cancelled check on main no longer opens or closes a failing-main episode. A skipped check still lets a pull request merge while main is clear, but never counts as fixing a check that fails on main, and the refusal says when the failing check was skipped on the pull request.
- The iPhone and iPad app shows that same cancelled state, instead of "No checks": a cancelled check is neutral there, never red, and is not counted as failed or asked to be fixed; a failing check still wins over a cancelled one.
- Automatic merges no longer wait on Quark's own rebases, and main's own commits are no longer recorded as leftovers after a merge: each rebase Quark pushes is recorded (old head to new head) before the push, and the local-work check ignores worktrees still on those heads and commits on the base branch as last fetched from the forge.
- A desktop signed out of your own Quark always has a way back in: Connections and a connection's details take the code there, and a refusal that has nothing to do with a code no longer offers a browser sign-in that can't work.
- `quarkd connections sign-in` on Linux keeps the sign-in. It was lost when the command ended.
- Waking or recovering an OpenCode worker no longer starts a new conversation when the session check merely cannot tell — a locked or unreadable database, or a lost link. Quark asks again on later ticks for about a minute, resuming the same conversation if it becomes readable, and only then starts fresh, saying so in the task's log. Opening a paused worker's terminal is remembered, so ticks carry it through the wait. A session that is gone, or a relay too old to answer, still starts fresh at once.
- OpenCode workers on a worker host no longer lose the host's own `OPENCODE_CONFIG_CONTENT` or `OPENCODE_CONFIG`: Quark first checks, in a session made as the worker's, whether each is set there, and uses the other variable (or neither, when it cannot tell) just as on its own machine.
- An OpenCode worker that starts without Quark's tools — both `OPENCODE_CONFIG_CONTENT` and `OPENCODE_CONFIG` taken, or a worker host that could not say whether they are set — now shows a warning on the task instead of only in the log: it says the worker cannot use Quark's tools and Quark may not notice when it is busy or done, names the two variables, and says to unset one and start the worker again. It clears on the next launch that has the tools, and when the task finishes.
- A brief starting with a dash (`- fix this`, `--help`, `--`) is no longer read as an option by Codex, Cursor Agent, Gemini CLI, Grok Build, Muse Code, Oh My Pi, Pi or Pi (signed). Codex and Oh My Pi, whose parsers were confirmed to treat `--` as end-of-options, get `--` before the brief; the others get a neutral first line above it, since `--` was shown not to work for Pi, works only partly for Gemini CLI, and could not be confirmed for Cursor Agent, Grok Build or Muse Code. Briefs embedded in a flag, such as OpenCode's `--prompt=…`, were already safe.
- When GitHub rate-limits the account, quarkd's GitHub calls share one hold per allowance (REST and GraphQL kept apart) until GitHub's reset time, learned from response headers, instead of each retrying at once; background calls answer at once and clicks go first, and background merges pause while a hold is on. Pull requests that have not changed are not re-read for comments (eight unchanged pull requests cost 960 GitHub calls an hour, not 3840), and a merge reads the pull request and its checks fresh first, so it does not merge on a state that could not be read.
- A worker on this machine whose harness could not be prepared (a corrupt Claude Code state file, a bad Codex or Kiro login, or hooks or reporting tools that would not install) no longer starts anyway on a trust, onboarding or sign-in prompt nobody sees, or without Quark's supervision. The launch fails with the cause, the same way it does on a worker host; a prepare that fails over a busy or locked file is retried instead. IBM Bob's outside-workspace warning is recorded on the task instead of only in the log.
- A dispatch classifier's `keychain:<service>` credential now works on Linux: it is read from Quark's own secret store (the system keyring when usable, else the sealed file), with a time limit and no prompt, so a locked keyring fails the classification and `on_failure` decides instead of holding up a task. On macOS it still reads the login Keychain with `security`, as before. On Linux, where Quark has no screen yet to save a classifier key, a credential that is not already in the store fails with a message pointing at `TYPESAFE_API_KEY` instead.
- A short GitHub rate limit no longer reads as "not signed in": Setup and system health say "couldn't check GitHub just now" (with the reason), offer no Sign in button and keep new workers starting, and look again within 30 seconds. Only a real sign-out (401 or no account) asks for sign-in.
- A classifier credential may now name only `quark/classifier` or a name under it (on macOS, also any service the user made themselves, but nothing under Quark's own `quark/` names), checked when settings are saved and again when the key is read, so a classifier can no longer be pointed at an account, Project or host secret and sent to a server of choice. A refused credential fails the classification and `on_failure` decides.
- Merge-when-green no longer merges a pull request while its worker still has a message from the coordinator or a person unanswered, or local commits past the pull request's head. A hold lasting thirty minutes tells the coordinator what holds it, and a pull request that lands anyway names the messages and commits left instead of ending its worker. A person's own Merge click still merges. A `done` summary saying "no problems" or "no prior behaviour changed" no longer counts as saying no pull request is meant.
- A worker's access token no longer appears in a process's arguments: every tmux window's variables go in a private file the pane shell sources and deletes, instead of `new-window -e NAME=value`, and a worker without the MCP `recall` tool reads memory through a `quark-memory` script that sends the header on curl's standard input and URL-encodes its words. A trailing `;` in an argument now arrives unchanged instead of ending the tmux command. Tightening `~/.quark` and worker files now removes group and other access only, so a runnable file keeps its run bit instead of becoming 0600.
- A merge that already landed is no longer reported again after a quarkd restart, and messages sent after it merged are no longer counted as left behind by it. While a task has another open pull request, a merged one is told with no leftovers named or recorded, and a merge that landed with work left is no longer shown to the coordinator as "merge held". A pull request that merged before this arrived is told with no leftovers named, once its task lands.
- When the `gh` and `git` scripts fall back to the real programs because quarkd or `quark-relay` cannot run, the real program's error messages, input, output and exit code now pass through unchanged, instead of its errors being hidden.
- Choosing Reject on a rewritten OpenCode permission question no longer allows the action. A rewrite of a permission question must keep each option mapped to an original choice (`Allow once`, `Allow always` only when offered, `Reject` always there), checked when the question is asked, and the answer is sent to OpenCode as the decision's name (`once`, `always`, `reject`), never as a position in the rewritten list. This applies to a rewritten question, identified by its hold id (`<task>:<key>`), as well as to one still in the worker's own wording. A rewritten question already open whose options cannot be mapped is refused at answer time and left open. Only a person may choose `always`, and making a rule from it is refused; the person's reason stays on the decision's record, not in the choice sent to OpenCode.
- Project secrets now show when a worker last received them, instead of always saying "not used yet". Quark records the time when a launch starts with the secret, on this machine and on worker hosts; a secret with no record says "No use recorded yet", since it may have been used before recording started, and replacing its value clears the record.
- Git started by Quark now uses the credential helpers of the repository it will really use — `git -C`, `--git-dir`, `--work-tree`, `-c` and `GIT_DIR` included — instead of those of the directory it was started in, which could override a repository's own helpers with `gh`'s. The `gh` and `git` scripts in `~/.quark/shims` also fall back to the real `gh` and `git` (with `gh` still off the session bus) when quarkd or `quark-relay` cannot run, for example while it is being rebuilt.
- A hosted Quark serves the app as it is on disk now, not the page it read at start. Rebuilding the app under a running quarkd is picked up by the next load, with no restart; while a build has emptied the folder, the listener answers temporarily instead of serving a page that names files that are gone.
- A worker's access token is no longer its generation id: each generation gets a random token, kept only as a hash in the event log and passed to the worker through its environment, so the generation id in folder names, log lines and command lines no longer lets anyone report as that worker or read the Project's memory. Generations already running keep reporting until they end, and `~/.quark` worker files, logs and databases are tightened to the user only on start.
- A message to a finished worker no longer waits forever and looks sent. While its worktree is still there, Quark starts its worker again with the message, resuming its conversation when it can and starting fresh with its brief otherwise; a cancelled, landed or cleared task, or one with no room for a worker, is refused at once with what to do instead. `relaunch` works for a finished task whose worktree is still there too.
- A worker reporting done with commits on no remote and no pull request no longer finishes as if its work had landed: Quark asks it once to push and open a pull request (or say that none is meant), and if it stays unpushed the task fails plainly instead of closing its issue.
- OpenCode's spinner no longer shows as an empty box in the terminal. Its `mini` interface draws the spinner with U+1FBE6 and U+1FBE7, which no font on a headless Linux host covers; the app now bundles a two-glyph fallback font for just those characters, after the user's terminal font, so ordinary text keeps its size.
- OpenCode's other work-spinner styles no longer show as empty boxes either. Their block frames use 17 BLOCK OCTANT characters (U+1CD00–U+1CDFF) that no font on a headless Linux host covers, so the bundled fallback font now draws those 19 characters in total (1,084 → 2,368 bytes), still only the spinner characters, after the user's terminal font.
- Merge-conflict file listing and squash-merge (landed-work) detection work on git before 2.38, not only with `git merge-tree --write-tree`: on older git the same trial merge is staged in a throwaway index and content-merged with `git merge-file` there, touching no branch, index or working tree. When git cannot answer, work counts as not landed rather than landed. Setup warns on git older than 2.34, the version Quark is checked against.
- On Linux with a systemd user manager, `quark-ptyd` and each worker session now run in their own transient systemd scope, so a memory kill (systemd-oomd) or a quarkd restart takes one worker instead of quarkd, the PTY supervisor and every worker at once. Without systemd, sessions start exactly as before.
- Starting a coordinator just after the last tmux window closed no longer fails with "server exited unexpectedly".
- New tmux windows keep the default 120x36 size on tmux 3.2, where a window added while Quark's control client is attached was sized 80x24 from that client instead of from `default-size`. Resizing a terminal also reaches the program in it on tmux 3.2, where a resize through the control client did not deliver SIGWINCH.
- A worker that had moved to a branch of its own, with changes it hadn't committed, can start again on its worker host.
  Quark leaves its files and branch as they were; until now it tried to switch branches and failed over the changes.
- Quark Desktop connects to a Quark on your Tailscale network over plain `http`, by the machine's full name
  (`http://<machine>.<tailnet>.ts.net:<port>`). Tailscale already encrypts that traffic. Other addresses away from this
  computer still need `https`.
- A worker on a worker host whose harness could not be set up there no longer starts anyway and lands on trust and onboarding screens. The launch fails with the cause instead, and a relaunch works once the host is healthy.
- A tab left open across a Quark update no longer shows a blank terminal stuck on "connecting…". It says Quark was
  updated and offers a reload, which keeps the text in message boxes. A terminal that fails to open for any other reason
  shows why, with a Retry that works, in the terminal drawer too. A diagram whose code didn't load says so instead of
  "does not parse".
- The unsent message in a side chat is kept when you leave it or reload.
- Dispatch rules for Pi, OpenCode and OMP no longer silently skip a candidate whose provider Quark cannot read quota for: the reason now says to mark it `pricing: "budget"` (no quota to check), the rule test judges it as dispatch does, and the rule editor has a “No quota to check” toggle with a warning on a candidate dispatch can never choose. “Why this agent” now shows how the chosen candidate was picked, including candidates passed over.
- GitHub no longer stalls when Quark runs on Linux with a locked system keyring, as after an unattended restart. The
  GitHub CLI waited there for a password prompt nobody could see, for Quark and for its workers. Now it uses the
  sign-in in its own config file, or Quark says that the sign-in may be in the locked keyring and
  [how to sign in without it](docs/getting-started/external-tools.md#gh-on-a-linux-machine-nobody-signs-in-to).
- Setup's "Connect GitHub" no longer opens a blank page on a self-hosted Quark. A deployment that names no connect
  page (`QUARKD_GITHUB_CONNECT_URL`) now shows the terminal sign-in instead; on a Linux host whose keyring can't be
  read, that sign-in keeps the sign-in in a file only you can read, so it never waits on a keyring prompt. An address
  the web app has no page for now says so, with a way back to All projects.
- Setup says it couldn't check your GitHub sign-in when GitHub doesn't answer, instead of "not signed in", and the PR
  center says above the list when it couldn't read GitHub and PRs may be out of date.
- QuarkBar notices when its live connection has gone quiet, and reconnects.
- Project secrets, account API keys and project tokens can be saved when Quark runs on Linux, also hosted. They go to
  the system keyring when it is unlocked, otherwise to a sealed file in Quark's home, and the app shows where each one
  is. [Where secrets are kept](docs/engine/credentials.md#on-linux) says what each protects against, and what to back up.
- A Quark that stores no secrets says why instead of failing when you add one.
- Deleting a project deletes the values of its secrets too.
- The welcome in a new project, Setup, system health and project secrets no longer call the machine Quark runs on
  "this Mac": it may be a Linux server.
- Quark Cloud on EKS adds a machine when a runtime or worker host finds no room, up to `worker_max_nodes`, and removes
  one that has been empty for 10 minutes. Until now it stayed at the number of warm machines, however full they were.
- A worker's work is saved within seconds of the end of each turn, also right after its host woke. When a crash of the
  host may have undone the newest work, the worker's conversation says so where it happened.
- A worker host that only waits for a machine with room is no longer reset and replaced as if it were broken. It says
  what it waits for, and starts once there is room.
- Cancelling or clearing a worker works while its worker host is asleep. Cancel takes effect at once, and Clear wakes the
  host to check for unsaved work first. A message now wakes the host too. Until now all three failed with "worker host is
  not connected", and the worker could never be cleared.
- A worker whose files were lost with its worker host can be cleared.
- A worker's work survives its worker host crashing. A crashed host comes back as it was when it last slept, hours
  earlier, and Quark took it for the same host: old agents ran on with old files, and the next checkpoint replaced the
  newer one on GitHub. Now Quark notices, ends those agents, and starts each worker again from its last checkpoint. A
  checkpoint never overwrites one it doesn't know: that one is kept under `refs/quark/wip-kept/`.
- One worker's command no longer takes a whole Quark Cloud worker host down with it. When the host is almost out of
  memory, Quark ends the largest command a worker runs there and tells its agent why; the agent and the other workers
  carry on.
- A worker host that runs but lost its connection is no longer put back to an old snapshot. Quark keeps asking for the
  connection, then puts the host to sleep and wakes it, which keeps its work. Pausing a Quark Cloud runtime for a
  snapshot no longer cancels a worker host that is waking up.
- A worker host that can't be repaired is no longer replaced while it may have work that isn't on GitHub. System health
  names the tasks.
- A worker restarted after its worker host was lost resumes its conversation. If the host was not connected yet, Quark
  found no conversation there and started a new one.
- Workers' work is saved at the end of each turn, not only every 5 minutes, soon after a host reconnects, and a minute
  after a save failed. System health says when a worker's work hasn't been saved for 10 minutes.
- A worker whose host crashed is no longer failed after two restarts, as if it had crashed itself. Workers lost together
  start again a few at a time, so they don't fill the host's memory again at once.
- A worker keeps its conversation when its worker host crashes: Quark copies it off the host with each save of its work,
  and puts it back before the worker starts again. IBM Bob and Antigravity workers start a new session instead.
- A worker in review that was lost in a crash or restart starts again when it gets a message. Until now it never did.
- OpenCode workers start, with the model they were given. Quark's command was not valid for OpenCode 2.6.7, so every
  worker with a model exited at once. Interrupting one works too.
- The Transcript view shows what OpenCode workers say and do, while they run and after they end. It stayed empty before.
  Workers started before this update show none.
- When Quark cannot read a harness's conversations, or one worker's, the Transcript view says so and leads to the
  terminal, instead of "No transcript yet."
- A worker that exits within seconds of starting, or twice on the same screen, fails at once with what its screen said, instead of being started again into the same problem (quark#550).
- The last words of an OpenCode worker that crashed or was cancelled in the middle of a reply now show in its transcript.
- Quark served to a browser no longer keeps old icons for a year after an update.

## 0.5.0-beta.3

### Added

- **Quick ask**: ⌘⇧K on any screen asks about what you are looking at and answers there, in a side chat, without
  interrupting the coordinator.
- `@` in the coordinator's message box lists side chats, workers and issues. A side chat adds its latest brief to your
  message, never its transcript; when it has none, or has answered since, one is drafted for you to check first.
- On Quark Cloud, an instance admin can open a runtime from Fleet and see it as a live map: its coordinators, its
  worker hosts with their CPU and memory, and the workers on each, coloured by project. They can also stop new wakes on
  a node, and allow them again: what runs there stays until it sleeps, then wakes on another node.
- On Quark Cloud, an instance admin can give one runtime more memory, on its page in Fleet, without a release. A running
  one is saved and restarts; one that ran out of memory comes back with more.
- A Quark Cluster that stays awake saves a snapshot every few hours and after an upgrade, so a crash costs less work. It
  pauses for a moment to do so, in a quiet minute, or at work once 4 hours overdue; agents carry on where they were.
  A message sent during that pause waits and goes through when it is over, and an open shell comes back by itself.
- A Quark Cluster that crashes comes back by itself, from its last snapshot, within about a minute. One that keeps
  crashing is given more time between tries, up to an hour, and shows in the instance alarms. Opening Quark tries at once.
- A Quark Cluster watches its memory. System health warns at 80%. At 90%, new workers and new projects wait until there
  is room. A move or import that would not fit is refused before it starts, and the message says how much it needs.
- The inbox shows everything waiting on you across every project, what is running, and what just failed or finished.
  Decisions, prompts and memories are answered on their cards. The decision log moved to **Decisions**.
- All projects opens with what happened while you were away: how much and when, what needs you, what failed and what
  got done.
- A message to a busy worker shows above its message box until the worker has it, with a way to take it back, and then
  how far it got: sent, read, answered. ⌘↩ sends it without waiting.
- Dispatch has a **Queue** tab: which tasks wait and why, who runs on which account, and how the line grew. Pause
  dispatch for one project or all, and set how many workers a project runs at once.
- A worker's **Cost** tab shows what each message cost, step by step to the total, by model and kind of token. Metrics
  compares workers the same way.
- A review loop for workers' pull requests. On each push Quark runs the project's verification gates, reports on the
  pull request and with a `quark/verify` status, keeps it a draft until a round passes, and sends a failure back to the
  worker. It is off until you turn it on in a project's Settings under Merging, because every push uses machine time.
- In the review loop, another agent reviews each change once its checks pass. It posts its findings on the lines they
  are about, and a blocking one fails the round and goes to the worker. By default it is a different agent than the one
  that wrote the change; the project's Settings pick another, or turn the review off.
- The review loop asks you when it cannot settle a change: after three failed rounds in a row (Settings can say another
  number, or every failed round), or when the worker disagrees with a verdict. You send the worker on, with advice if
  you like, or accept the change as it is. Metrics shows how many rounds pull requests take.
- Once a change passes its review, the review loop has an agent launch the app and use what the change touches, as a
  person would. A feature that does not work fails the round, and its screenshots and logs show under Evidence. The
  repository says how to launch and use its app in a `.agents/skills/verify-*` skill; without one the step is skipped.
- Quark gives a repository that skill when it has none: the coordinator starts a task that writes it, for a web, desktop
  or mobile app, a command line, a service, Kubernetes, or a data or ML pipeline. A weekly check keeps it current, which
  you can change or remove under Automation.
- Coordinators are asked to link issues when one team waits on another: an issue that names another team's open issue,
  or a status report that names a team, says what is not linked yet and how to link it. A team can now read the other
  teams' issues to find the one it waits for, and `group` shows each team's links (quark#614).
- Project memory now knows how old, how used and how certain each memory is. Sessions start with the memories that count
  most and the ones that bear on their work instead of the first of an alphabetical list, coordinators and workers search
  the rest by words with `recall`, and a wake names the few memories that bear on it.
- A memory proposal can say which memories it replaces. Replaced and forgotten memories go to an archive with their text,
  and can be put back.
- The Memory screen shows what a project knows: an Atlas of memories by what they say, a River of what was learned when,
  each memory's strength and lineage, the curator's proposals to accept or decline, the charter, and the archive.
- A curator looks over each Project's memory at night and proposes what to merge, replace, retire, confirm or move to the
  docs, and a short charter every session reads first. It changes nothing until you accept, unless you let it archive.
- A program office and its teams show together: teams sit under their office in the left list, the project header says
  which one you are in and switches between them, All projects frames them, and the office's Overview says which teams
  wait for which (quark#614).
- Codex on Quark Cloud signs in with the person's ChatGPT plan (Codex's own device sign-in) or their OpenAI API key, and
  Claude Code with their Anthropic API key as well as a subscription token. The Quark Cluster's edge seals and
  refreshes them; runtimes hold only a placeholder (quark#636, quark#637, quark#645).
- Custom project secrets on Quark Cloud (Settings > Connections > Secrets): a project keeps its own values, sealed and
  added at the Quark Cluster's edge, within the policy its org sets in the console (quark#652).
- Quota for Quark Cloud sign-ins: each sign-in on Your agents shows how much is left, and a Claude subscription token's
  is read from its rate-limit headers (quark#634, quark#661, quark#666).
- Quark Cloud Platform in the console, for the people who run a Quark Cloud: every org, runtime and node with alarms, and
  a Sign-in page for a Quark Cloud that only lets in people on its list (quark#587, quark#621).
- Worker hosts keep checkpoints of unfinished work, so a clone lost in a crash comes back with its commits and
  uncommitted files. Placement counts memory, and a host that crashes or sticks while going to sleep is repaired or
  replaced (quark#589, quark#591, quark#599, quark#603, quark#606).
- Runtimes on Quark Cloud act on GitHub as their owner, reaching every repository the owner can where the Quark GitHub
  App is installed (quark#578).
- A Project's cloud account has an AWS region, and its credentials reach workers on worker hosts too (quark#584,
  quark#585).
- Background job notices from Kiro and Claude Code show as job cards in the transcript, with the command, result and
  output, instead of as a message from you (quark#547).
- Split a project where it lives: `/v1/projects/{id}/split` keeps a plan to divide a project into teams, with a
  revision so the coordinator and people can both change it, and `/split/preview` shows what each team would take, what
  stays and what stands in the way. Applying it (`POST /v1/projects/{id}:split`) makes the teams and turns the project
  into their program office; `:unsplit` puts everything back and archives the teams. Coordinators
  read and write the plan (`split_plan`, `propose_split`) and only a person applies it. In the app, Settings > Lifecycle >
  Split into teams asks the coordinator for a plan and opens its review: who takes what, with each item movable to another
  team, then the teams being set up, and Undo with what it would leave behind (quark#614).
- Hand work to another project, or merge a project into one: `/v1/projects/{id}/transfer` keeps a plan of the issues,
  memories, answered decisions and library files to give, or `merge` for everything, and `/transfer/preview` shows what
  goes, what stays and what stands in the way. `POST /v1/projects/{id}:transfer` applies it: issues keep their ids,
  history and dependencies, and a merged project is archived. `:untransfer` brings everything back with the work done on
  it since. Coordinators read and write the plan (`transfer_plan`, `propose_transfer`) and only a person applies it.
  In the app, Settings > Lifecycle > Hand work to another project and Merge into another project start a plan and open
  its review, with Undo after (quark#614).
- Rename or drop a team: in the review of a split plan, and from the Teams list on a program office's Overview, where
  dropping a team merges it back into the office or makes it a project of its own (quark#614).
- Move a group: a program office and all its teams move to a Quark Cluster together, keeping their ids, office and issue
  links, and Undo move and Move back take the whole group (`group` on `POST /v1/projects/{id}:move` and
  `GET /v1/projects/{id}/export`). Open issue links with a
  project that stays behind stop a move until they close or you remove them (`DELETE /v1/projects/{id}/links/outside`). Starting from a team, the app offers the whole group or taking the team out first. The
  app no longer offers to split a project while moving it. Issue links that arrive with an import now hold their issue,
  and moving a project again after undoing a move wakes its copy there (quark#614).
- A team, or a program office with teams, no longer moves to a Quark Cluster alone, which dropped its office and its links
  to other teams' issues: `:move` answers 409 `in_group`, and Settings says to take the team out first (quark#614).
- Workers on Codex, Kiro, IBM Bob, Antigravity and Pi get Quark's own tools (`report`, `ask`, `artifact`, `done` and the
  rest), as Claude Code's already did, and Claude Code, Codex, Kiro and Pi workers tell Quark when a turn ends. Pi
  workers resume their conversation after a restart, a Bob worker's conversation on a worker host shows in the app, and
  Bob, Antigravity and Pi workers that stop on a passing connection error are asked to carry on.
- Workers can publish text to the library without a file, and list and read what is there (`artifact` with `content`,
  `artifacts`, `read_artifact`).
- Connections in the desktop app: a switcher at the top of the left list (This computer is always first, ⌘1 to ⌘9,
  open in a new window), a Connections screen to add, rename, check, sign in or out of, and remove them (from the row or its details) and to pick
  the one Quark opens on, and a page with a way back to This computer when one doesn't answer or is signed out.
  Signing in to Quark Cloud no longer moves the window. Replaces the status bar menu and the Quark Cloud panel.
- Kiro on Quark Cloud signs in with the person's AWS Builder ID (device sign-in on AWS's page) as well as a Kiro API key;
  the edge keeps and refreshes the tokens and runtimes hold only a placeholder login (quark#647).
- Move as teams: a Project with a split plan (`export/teams/` in its workspace) moves to a Quark Cluster as its teams and
  their program office (`split` on `POST /v1/projects/{id}:move`, `GET /v1/projects/{id}/split-plan`); Undo move archives
  them all; a library file several teams list goes to the program office, like a shared memory (quark#614).
- Issues across Projects in the app: an issue's Blocked by names issues it waits for in other Projects, a new
  Blocks section lists issues elsewhere waiting for it, and Beads gates no longer show as issues (quark#614).
- Issues across Projects: an issue can wait for one in another Project (`POST`/`DELETE /v1/projects/{id}/links`,
  or `<project>:<issue>` in a coordinator's `blocked_by`). A Beads gate keeps it out of the ready list until the
  blocker closes; quarkd then resolves the gate and tells the waiting coordinator. Issue listings now include
  Beads gates (quark#614).
- Program offices in the app: Settings › General › Program office puts a project under one; an office's Overview
  lists its teams with their work and open decisions; a team's Library shows the office's artifacts; decisions a
  team asked its office are marked "From the team" (`brief.team`) (quark#614).
- Group briefs: a team's coordinator prompt names its program office, the office's charter, the group's pinned plan
  and the other teams, and a program office's names its teams; a team's workers get the group's memory beside the
  team's own (quark#614).
- Program office coordinators: `send_to_team` messages a team's coordinator, `handoff` files an issue in a team's
  tracker and tells its coordinator, `group` rolls up each team's work and open decisions, and `group_memory` reads
  the group's memory (quark#614).
- Team coordinators in a group: `group` shows the parent, the teams beside it and the parent's open decisions and
  library; `read_artifact` reads the parent's artifacts; `ask_user` with `parent` asks in the parent and the answer
  wakes both coordinators; `report_status` leaves the parent's coordinator a note (quark#614).
- Parent Projects: `PUT /v1/projects/{id}/parent` puts a Project under a program office, one level deep, and
  `GET /v1/projects/{id}/children` lists a parent's Projects. A split's `parent` target, or `--rest` from
  `quarkd export --split`, becomes the other targets' parent on import (quark#614).
- Split from a folder of team plans: `quarkd export <project> --split <dir> [--rest <name>]` reads `teams/<team>/`
  (`project.yaml`, `issues.jsonl`, `memories.jsonl`, `artifacts.txt`, `instructions.md`, `first-sprint.md`); memories
  several teams share go to the `--rest` program office. A split target's `instructions` replace its
  `instructions.md` (quark#614).
- Move back: `POST /v1/projects/{id}:return` archives a moved Project's copy at the target, brings its Project repo,
  decision answers, issues and memories back over the frozen copy and runs it here again; the desktop app's Moved card
  has Move back. On a Cluster, members may move, return and archive their own Projects, so a Project also moves
  Cluster to Cluster (quark#614).
- Desktop app: Settings › Lifecycle › Where this project runs moves a Local project to your Cluster on Quark Cloud,
  with a preview of what goes, what stays and what blocks it; a moved project shows Open on Quark Cloud and Undo move.
  After signing in to Quark Cloud, the Cloud panel offers the move once (quark#614).
- Move a Project: `POST /v1/projects/{id}:move` sends it to another Quark (such as a Cluster) with a short-lived
  token, then freezes it here; `:unmove` archives the copy there and brings it back. Refused while workers are at
  work (quark#614).
- Move preflight: exports resolve local-folder repos to their origin, leave memories about the machine behind and
  list workers still at work; imports switch a coordinator to an agent set up here and rebuild `dispatch.yaml` from
  this Quark's agents. Both report `checks` (quark#614).
- Project split: `POST /v1/projects/{id}/export` with targets that each take issues (by id or label), memories,
  decisions, memory proposals and artifacts, one taking the rest. Dependencies cut by the split become links between
  Projects, recorded on import and listed by `GET /v1/projects/{id}/links` (quark#614).
- Project import: `POST /v1/imports/project` and `quarkd import project <bundle>` make a Project from a bundle,
  with its Project repo, Beads issues and memories, decisions and memory proposals; a moved Project keeps its id.
  Imported decisions can be answered and tell the coordinator. Importing again finishes a pending import (quark#614).
- Project export: `GET /v1/projects/{id}/export` and `quarkd export <project>` write a Project as a
  `quark.project.v1` bundle: its settings, its Project repo (instructions, dispatch rules, memory, library) with Git
  LFS objects, its Beads issues and memories, its decisions and its memory proposals under review. No sign-in or key
  is ever in it. `dry_run` lists what it would hold. First step toward moving and splitting Projects (quark#614).
- Quark Cloud: an org admin can list up to 10 existing roles agents may pass (iam:PassRole) with an AWS account in
  Quark Cloud's own account (Connections › the account's Settings › Roles agents may pass), such as a CloudFormation
  service role or an EC2 instance role. Quark's guard lets sessions pass exactly those, only to CloudFormation and
  EC2, and still never Quark's own roles. Before, the guard refused passing any role outside `/quark-agents/`.
  A runtime drops the AWS credentials it keeps for an account when that list changes (within its 5-minute sync), so
  its workers don't wait out the hour for the new roles.
- System health: the app and the coordinator can now tell why work isn't happening. `GET /v1/system-health` folds
  worker hosts (down, being repaired, or past repair), workers waiting for room or blocked, workers that failed to
  start in the last 15 minutes, signed-out or exhausted accounts, and missing setup into `ok`, `degraded` or `down`
  with a plain-words problem list. The status bar shows its light and opens the list; a banner shows while new
  workers can't start, something waits on you, or Quark is repairing a host. The coordinator gets a `system_health`
  tool, and `start_task` says when the Project's health is not ok.
- Quark Cloud admins choose how runtimes move to a new release on the console's Updates page: by hand, while each
  runtime sleeps (it wakes on the newest release, nothing running stops), or in a weekly window set in their own time.
  `GET|PUT /v1/orgs/{org}/updates`; quark-control upgrades due runtimes every five minutes.
- Every build says exactly what it is. A build after a release reports `0.5.0+51.gdefcd16d17d2` (51 commits after
  0.5.0, at that commit, `.dirty` when built with uncommitted changes) in the status bar, `quarkd --version`,
  `/v1/health` (`build`, `commit`), Quark Cloud's `/healthz` and the version each Quark Cluster reports to Quark
  Cloud. Releases still read as their plain version. New crate `quark-build`; image builds pass the commit in
  `.quark-build`.
- About Quark in the app menu (and the status bar's version) shows the app's, quarkd's and, on a Quark Cluster, Quark
  Cloud's versions, how far each is after its release with a link to what changed, and Copy details for bug reports.
- Quark Cloud releases: each EKS deploy that changes what runs is a release with a dated id (`2026.12.17.1`), its
  build, commit, images and the pull requests merged since the release before. `eks.py deploy` refuses uncommitted
  changes and commits not on origin/main (`--hotfix` allows the latter, marked hotfix). quark-control records each
  release when it starts (`QUARK_CONTROL_RELEASE`), serves them at `GET /v1/releases` and names the current one in
  `/healthz`.
- Console Updates page (everyone): the running Quark Cloud release, the release history with its pull requests, and
  which release each runtime runs, how far behind it is, and Upgrade with what the upgrade brings (admins for every
  runtime, members for their own).
- Telemetry on Quark Cloud is deployment setup: Quark Cloud sends only when deployed with `POSTHOG_KEY` (on EKS, from
  the instance's `telemetry.env`), and gives that key to its runtimes and the console. Without a key, telemetry is off
  and hidden everywhere: no org policy, notice, Your account section or Privacy item. Builds without a key also hide
  Privacy and the first-run ask.
- Quark Cloud telemetry is sent as the person (their Quark Cloud user id) grouped under their org, from runtimes and
  from the console, which now sends analytics at the person's level in each org. `QUARK_CONTROL_TELEMETRY=off` turns
  it off for a whole Quark Cloud; the kind deploy sets it.
- Quark Cloud org telemetry policy: admins set the default level, the level required to use the org and the highest
  allowed (Org settings). Members see the org's telemetry notice when they join and agree to it; a raised requirement
  asks again, and projects don't open until they agree. Each person picks their own level in Your account, and each
  runtime sends at its owner's level.
- With telemetry on, more product events: `project_created`, `coordinator_started`, `pr_opened`, `pr_finished`,
  `account_changed`, `artifact_published` and `worker_stalled`. Ids, counts, enums and durations only. The app
  sends `app_action` for each change it makes through quarkd's API: method, route pattern with ids hidden, and
  whether it worked.
- Telemetry's `content` level: tool spans carry the tool's input and output, and prompts and replies are sent as
  spans in the same trace, all passed through a secret scrubber and cut to 8,000 characters. Below `content` no text
  is sent.
- With telemetry on, each tool call in a worker's or coordinator's transcript is sent as a PostHog `$ai_span` (kind,
  tool name, error, timing, lines changed), a finished worker closes its trace with `$ai_trace`, and
  `task_dispatched`, `worker_finished` and `decision_answered` product events are sent. No titles, notes or text.
- With telemetry on, every agent turn Quark reads (workers and coordinators, every harness) is sent as a PostHog
  `$ai_generation`: model, provider, tokens, cache tokens and cost, grouped by task into traces. No prompts or output.
- Privacy in the app menu: choose how much Quark shares (off, usage, or usage and content) and see the events it
  recorded. Release builds ask once. At usage the app sends PostHog autocapture with text masked, masked session
  replay (terminals, transcripts and diffs blocked), heatmaps, web vitals, exceptions and surveys; content shows
  text. Off, the analytics library isn't loaded.
- Opt-in telemetry, off by default ([docs](docs/configuration/telemetry.md)). Levels are `off`, `usage` (product
  events and AI usage metadata, no content) and `content`, set with `GET|PATCH /v1/telemetry`. `DO_NOT_TRACK`
  turns it off, `QUARK_TELEMETRY` sets the level, and builds from source send nothing. `quarkd telemetry` and
  `GET /v1/telemetry/recent` show every event recorded, sent or not.
- The Quark mark is back in the console. The nav opens with the mark and Quark Cloud, linking to Home; both Open
  Quark controls carry the mark; and tab titles end with Quark Cloud. The sign-in pages and the app's left list
  show the same plain mark, from one shared part (`ProductMark`, bare by default in the design system too).
- A Project on a Quark Cluster chooses one of its org's cloud accounts its owner may use
  (`GET|PUT /v1/projects/{id}/cloud-account`), and its agents get AWS credentials for it: the core serves them on
  loopback (`AWS_CONTAINER_CREDENTIALS_FULL_URI`, with a token for that Project only), an hour at a time from Quark
  Cloud, kept until 15 minutes before they expire. Workers on worker hosts don't get them yet.
- AWS accounts for an org on Quark Cloud, with no keys kept. An admin creates a role in the org's account that trusts
  the Quark Cluster's own AWS identity with the org's external id (`GET /v1/orgs/{org}/aws/setup` gives the trust
  policy), and adds it (`/v1/orgs/{org}/cloud-accounts`, checked by assuming it), for everyone or only people chosen.
  A runtime's core gets an hour's credentials for an account its owner may use
  (`POST /v1/data-planes/{dp}/cloud-accounts/{id}/credentials`), and an account AWS refuses shows as `refused` until
  it is checked again. `QUARK_CONTROL_AWS_PRINCIPAL` names the role; the gateway's role may assume orgs' roles with a
  `quark-org_*` external id.

- AWS accounts in the console. An admin adds an account on Connections by creating a role Quark may assume, which
  is checked as its ARN is typed, and chooses who may use it. Agents get short-lived access and no key is stored.
  An account AWS starts refusing says what to fix, and Your account lists the accounts your orgs let you use.
- A project on Quark Cloud picks the cloud account its agents work in, under Settings > Repositories > Cloud account,
  from the accounts its owner may use. A chosen account that is later removed or closed to the owner is flagged as
  needing attention. The setting is left out where there is nothing to pick.
- Jira and Linear as an org's issue trackers on Quark Cloud. An admin turns Jira on with the org's site (checked to be a
  Jira Cloud site) or Linear with its workspace (`GET/PUT/DELETE /v1/orgs/{org}/trackers[/{kind}]`,
  `GET .../trackers/jira/check?site=`), and each person signs in as themselves on Your account
  (`/v1/me/trackers/{kind}`: a Jira API token with its email, or a Linear key). The token is sealed at the Quark
  Cluster's edge and added only to their own runtimes' requests to the org's tracker host; Quark Cloud keeps none, and a
  Project using that tracker needs no token of its own. Runtimes report each project's tracker, for the counts.

- A Claude sign-in of yours that Claude Code refused (an expired token) shows as `broken` on Your account
  (`GET /v1/me/agents` `state`, else `ok`; `null` for agents whose refusals Quark doesn't notice yet) until you save it
  again: a project runtime's heartbeat now reports the sign-ins its blocked workers were refused.

- Jira and Linear in the console. An admin turns each on for the org on Connections with its Jira site or Linear
  workspace, and sees who has connected. Each person connects their own account once in Your account, by pasting an
  API token or key that is checked first, so agents read and update issues as them.
- Quark Cloud's sign-in pages follow the console's new design. Signing in says what Quark gets from GitHub; a first
  visit names the org, or lists the invitations waiting for you; an invitation shows who is joining, as what and
  until when; and connecting a device shows the device's name and its code to check before you connect it.
- Quark Cloud's API for Your account: `GET /v1/me/agents` adds each sign-in's `harness`, `method` and `projects`
  (how many of your projects use it); `GET /v1/orgs/slug-available?slug=` checks an org slug as it is typed; a
  browser's sign-in is named for what it is, such as "Chrome on macOS", in your sessions.
- Quark Cloud's API for the console's Usage and Org settings pages: `GET .../usage?month=YYYY-MM` for any month, with
  `previous_awake_hours_to_date` and each runtime's `last_awake`; `POST .../data-planes/{id}/wake` starts waking a
  runtime (202, or 409 `no_room` when the Quark Cluster is full); the fleet's `wake_error_since`; a taken slug
  answers with `error.suggestion`; `DELETE /v1/orgs/{org}` with `{confirm_name}` deletes the org's runtimes too, in
  one step; the summary counts `runtimes`.
- Quark Cloud's API for the console's Agents and Connections pages: `GET .../agent-policies` adds `connections`, how
  many people in the org signed in to each agent themselves (and, for admins, who, how and when);
  `GET .../github` adds who linked the installation and when, how many repositories it reaches, and where to
  manage it on GitHub.
- Quark Cloud's API for the console's People and Projects pages. Each project row adds `created_at`, `activity`
  (`working`, `needs_you` or `idle`, as its runtime last reported), `last_active`, `agents` (harness ids),
  `repositories` (`owner/name`, never a URL) and `kept_until`. Admins, and each person for their own row, see a
  member's `agents`, `projects` and `last_active`. `POST .../invitations` takes `logins` and `emails` and makes one
  invitation each; an email is a label, since Quark Cloud sends no mail. Invitations list `email` and `state`
  (`invited`, or `expired` for 30 days). `POST .../invitations/{id}/link` gives an invitation a new link. A person
  removed from an org has their runtime there stopped and kept for 30 days, or given back if they rejoin.
- The console's Your account page is rebuilt, and with it every console page is on the shared parts. It shows your
  profile, your agents, your GitHub connection, the devices you are signed in on (sign out one, or everywhere else)
  and your orgs with your projects in each. Connecting an agent is one dialog, on Home and on Your account alike:
  paste the token or key, and a refusal is said beside the field. The console's old stylesheet and parts are
  removed.
- On Quark Cloud, the Quark app's Accounts tab is Your agents: the same list as the console's Your account, kept by
  Quark Cloud, so an agent connected in one place shows in the other. Quota, pools and worker hosts are under
  Advanced; adding a key or removing an account there is gone.
- The console's Usage and Org settings pages are rebuilt. Usage shows the month's runtime hours, how many runtimes
  are awake and usage by person, downloads the month as CSV, and opens a panel for one runtime (state, projects,
  awake time over the last 14 days) with Put to sleep, Upgrade and Delete, and Try waking again for one that
  can't wake; a runtime's old page now opens that panel. Org settings holds the name, short name and owners, how
  people sign in and join, and deleting the org with its projects in one step by typing its name. No browser confirm or prompt box is left on these pages.
- The console's Agents page is rebuilt and Connections is a page of its own. Agents has one switch per agent with the
  ways people may sign in beside it; turning on IBM Bob asks you to accept its license once for the org, and turning
  off an agent people use says who is affected first. Where Quark Cloud reports it, each agent shows how many people
  connected it and who. Connections holds GitHub (connect, choose repositories, use another account, disconnect) and
  the issue trackers that come with it.
- The console's People and Projects pages use what Quark Cloud now reports. People shows the agents each person
  connected, invites by GitHub username or email (each gets a link to send; Quark Cloud sends no mail), and makes a
  new link for an invitation whose link was lost or expired. Projects shows whether a project is working, needs you
  or is idle, its repositories and agents, when a removed person's project is kept until, and deletes a project of
  your own after you type its name.
- The console's People and Projects pages are rebuilt. People lists members with their role, projects and last
  activity, changes roles from a menu with Undo, and removes, leaves, invites and withdraws through dialogs, with
  invitation links shown to copy once. Projects lists Quark projects with owner, state, repositories and last
  activity, filters to yours or those needing attention, and opens a details panel that a link can point at. New
  shared parts `Drawer` and `Facts`.
- The console has a Home page and a new frame. Home shows setup steps until an org is ready (GitHub, agents, your own
  agent), then what needs an admin, your projects and your agents. The nav shows only the pages your role can use, the
  org switcher and Create an org sit at the top, and your account, appearance and Sign out sit under your name. Tools
  is now Agents, You is Your account and runtimes moved from Settings to Usage; old links still open the right page.
- Shared controls for the console redesign in `app/src/ui`, each in the component catalogue: `Dialog` (replaces
  browser confirm and prompt boxes), `ToastProvider`, `Banner`, `AgentRow`, `SetupList`, `SecretField`, `CopyField`,
  `TokenInput`, `RolePicker`, `PersonMark`, `StatTile`, `UsageBar`, `EmptyState` and `Spinner`. `Menu` items can be
  marked as removing something and carry a second line.
- Quark Cloud's API for the console's Home: every user carries `avatar_url` (their GitHub avatar);
  `GET /v1/orgs/{org}/setup` (admins) says what's left of setting the org up, and `PUT .../setup/agents_chosen` and
  `.../setup/invite_skipped` mark those steps; `GET /v1/orgs/{org}/summary` gives the org's admins to anyone in it,
  and its counts to admins.
- The design system has a standard loading screen, `QuarkLoader`: the app's waking animation as a reference
  component with guidelines ([docs/design-system](docs/design-system/components/QuarkLoader/README.md)).
- An org admin accepts IBM Bob's license once, on the console's Tools page under Agreements, after reading it as
  Bob ships it in their runtime. Quark Cloud passes the acceptance to every runtime in the org with its agent
  policies, and each records it, so no worker on any host stops to ask.
- Your own sign-ins, set once on the console's You page and used in every project you own: a Claude subscription
  token from `claude setup-token`, a Kiro API key or an IBM Bob API key. The Quark Cluster seals each with KMS at its
  edge and adds it to your projects' requests there, so it never enters a project and Quark Cloud keeps only its last
  four characters. Each project keeps an account for each, owned by you, as long as the org's agent policies allow
  that agent and way of signing in. Leaving an org stops your sign-ins going into your projects there.
- One-time agreements a harness asks for on each new machine (IBM Bob's license) are accepted once, where the agent is
  turned on: Connect an agent and Accounts show the license text the installed Bob ships, with an Accept button
  (`GET`/`POST /v1/harnesses/{id}/consents/{consent}`). Quark keeps who accepted it and when (`~/.quark/consents.json`) and
  writes Bob's own record on every worker host before Bob starts, so a new host or Cluster never stops a worker on it.
  Accepting it on a worker's screen counts too. Quark never accepts one by itself.

- The console has a You page for every role: your profile and how you sign in, your orgs with your role in each (open
  or leave one), and every place you're signed in, each with Sign out. New endpoints `GET /v1/me/identities`,
  `GET /v1/me/sessions` and `DELETE /v1/me/sessions/{id}`.
- An org has owners: admins who also rename it, change its slug, make or remove owners and delete it, from the
  console's Settings (General, Owners, Delete this org) and People. An org always keeps one owner; each org's earliest
  admin became its owner. Each org also has a slug for its links (`PATCH`/`DELETE /v1/orgs/{org}`,
  `PUT /v1/orgs/{org}/members/{user}/owner`). The console's nav shows your role in the org, not "Admin" for everyone.

- Usage by Cluster in the console: how long each Cluster's core was awake this month, on the Clusters list and as daily
  bars on a Cluster's new Usage tab. Quark Cloud adds it up from each core's minute heartbeat (`GET /v1/orgs/{org}/usage`).

- A Project's coordinator and workers sign in as its owner: with no pool named, the owner's own ready sign-in goes
  before the default login. On a team Cluster the default login is the Cluster admins', so a developer's Project ran
  under theirs (or failed to start) before.

- On a team Cluster every member starts their own Projects (and retries a failed setup); changing or deleting a Project
  stays admin. Before, only admins could, so the developer welcome's "Start your first project" ended in a 403.
- A new Project on a Cluster opens on "Getting <name> ready": signed in as you, its repository, connecting an agent,
  and a first issue. A clone the Cluster's egress refused says the org hasn't linked GitHub yet, in plain words.

- `just kind-up` leaves everything running: it moves Cluster cores and workspaces to the new images, then serves
  quark8s (localhost:8090) and Quark Cloud (quark.localhost:8091) in the background, after stopping earlier serving
  and any port-forwards a killed run left behind. `just kind-close` stops it; `--no-migrate`/`--no-serve` opt out.

- The Quark loading screen in the app too: it covers the window while a Cluster resumes, and every
  screen that waits for the daemon or Cluster shows its small form instead of a bare line.

- New project follows its design: the repository first, then the project's name (taken from the
  repository until you type one), then the coordinator agent as a card with "Use another agent";
  the goal, workers, delivery and workspace folder sit under More options.

- The console's Tools page manages every kind of tool in one place, a section for each: Agents
  (moved from Settings), Source control (the GitHub App, moved from Settings), Issue trackers and
  Clouds. Settings keeps how people sign in.

- A welcome on a Cluster's home for someone who hasn't started a project there yet: pick one of
  the org's repositories, or paste any Git URL, and go on to New project; or download the desktop
  app. A Cluster no longer opens Setup's machine checks on its own: its machine is its admins' to
  look after.

- A Cluster's own agent logins, which nobody added, are its admins' to disable or remove; a
  person's own stay theirs alone. A Cluster no longer keeps org-provided key accounts: the org
  holds no sign-in.

- In a team Cluster, every developer signs in to agents as themselves: any member adds their own
  account in Accounts, it is marked as theirs, and only work in Projects they own runs under it. Only
  they see or change it: admins choose which agents are available, not anyone's sign-in.
- Connect an agent, on a Cluster's Accounts screen: the agents the org approved, each with a button
  for every way in it allows (sign in with a subscription token, or your own API key), then the ones
  the Cluster can't take yet and the ones the org doesn't allow.

- A Cluster keeps to the org's agent choices: Add account in the Quark app offers only the agents
  the org allows and the ways in it allows (on a Cluster, a subscription token for Claude Code, an
  API key for IBM Bob and Kiro), and quarkd refuses anything else (`GET /v1/agent-policies`; Quark
  Cloud `GET /v1/data-planes/{dp}/agent-policies`). Settings in the console marks the ways a
  Cluster can't take yet.
- In a Cluster whose org hasn't linked GitHub, the setup check says so and opens Quark Cloud's
  settings, instead of showing GitHub's "egress denied".

- The console's Settings page: the org's GitHub (link or unlink the Quark GitHub App installation)
  and which agents people may use, with the ways they may sign in to each (subscription, their own
  API key). Every developer signs in to an agent as themselves; the org never holds the credential
  (`GET`/`PUT /v1/orgs/{org}/agent-policies`).
- A page for each Cluster in the console, with Fleet (its coordinator and worker hosts, awake or
  asleep), Health (its checks) and Settings, and Put to sleep, Upgrade and Delete for its owner and
  admins. The Clusters list flags a Cluster on an older image and offers Upgrade all. Quark Cloud
  asks the Quark Cluster to do it (`POST /v1/orgs/{org}/data-planes/{dp}/suspend`, `…/upgrade`;
  workspace-gateway `POST /_clusters/<dp>/suspend`, `…/upgrade`, and `current` on `GET`).
- Test people on a Quark Cloud on this machine (`QUARK_CONTROL_TEST_PEOPLE`, on in kind): sign in as
  a made-up person beside GitHub, to try invitations and a second developer.
- In a Cluster, the setup check's Connect GitHub opens Quark Cloud's console settings, where an admin
  links the org's GitHub.
- The admin console is Quark Cloud's own web app at `/console/`, across all of an org's Clusters: a
  Clusters page with system health, state from the Quark Cluster (running, asleep, needs
  attention), owner, worker hosts awake, version and last used, with search and filters, new and
  delete; and a People page (roles, removing someone, invitations). It replaces the Quark app's
  Admin screen; the app links to it. Quark Cloud records who made each Cluster
  (`created_by`) and reports what the Quark Cluster says about them (`GET /v1/orgs/{org}/fleet`).
- Quark Cloud's browser pages follow the Quark Cloud design: sign-in ("Continue with GitHub", and
  a page for a sign-in that didn't finish), getting ready as setup steps, couldn't start, and an
  invitation page that says what joining brings (the org's signed-in agents, its GitHub
  repositories, how many people) with Join, Decline and Switch account. A new `/device` page
  signs another device in by the code it shows, which the device flow's `verification_uri`
  already pointed at.
- `just kind-cloud-github-app` registers Quark Cloud's GitHub App for the local Quark Cluster through GitHub's
  manifest flow and keeps it in `~/.config/quark-cloud/`, so `kind-up` from any checkout signs people in with GitHub.
- The admin console: an Admin screen in the Quark app for an org's Clusters (state, worker hosts,
  version, last seen; new and delete) and its people (roles, removing someone, invitations with a
  link to send, withdrawing one). It works in the desktop app and in a browser showing a Quark
  Cluster, which gets a short token for Quark Cloud's org API from its session cookie
  (`POST /v1/auth/web/session`, same origin only). Quark Cloud lists and withdraws invitations
  (`GET /v1/orgs/{org}/invitations`, `DELETE …/{id}`) and serves invitation links at
  `/invite/<code>`, which sign in first when needed and then join the org.
- A Quark Cluster's core runs its workers on worker hosts of its own: actors it makes, wakes and
  puts to sleep through Quark Cloud (`/v1/data-planes/{dp}/machines/{name}`, backend `cluster`),
  which passes the calls to the Quark Cluster. Each core gets `CLUSTER_WORKER_HOSTS` of them
  (default one) and then takes no workers itself. A worker host is joined to its core when the
  core waits for it, with a knock carrying a one-time nonce, and sleeps after its idle minutes.
- The Quark Cluster can run a Cluster's worker hosts as actors of their own (template
  `quark-worker`), each made, woken, put to sleep and deleted through the cluster API
  (`/_clusters/<dp>/machines/<name>`). Actors can't dial out, so the gateway joins a worker host's
  relay to its core through each actor's workspace-pairing bridge, knocking on the core with the
  one-time nonce the core gives it. `quark-relay accept` is the worker host's end, and the
  workspace image now carries `quark-relay`. Deleting a Cluster deletes its worker hosts.
- An org admin can give the org's Clusters an agent: `PUT /v1/orgs/{org}/agents/{kind}` on Quark
  Cloud takes an Anthropic, IBM Bob or Kiro key. The key goes to the Quark Cluster, which seals it
  and adds it at its egress to the org's Clusters' requests to that provider. Quark Cloud keeps
  only the key's kind and last four characters, and nothing in a Cluster can read the key. A core
  learns its org's agents from `GET /v1/data-planes/{dp}/org-agents` and keeps an account
  "Provided by your org" for Bob and Kiro, so members' agents start signed in: an agent with no
  pool runs under it where no one is signed in to that harness.

- A Cluster's GitHub token stays outside its sandbox. On the local Quark Cluster with Quark Cloud's
  GitHub App in `deploy/k8s/.env`, Quark Cloud gives a Cluster's core only a placeholder token, and
  the cluster's egress gateway puts the org's installation token on requests to github.com and
  api.github.com, taking it from Quark Cloud through github-credential-provider. git, gh and issue
  tracking work as before; nothing in the core can read the real token. Quark Cloud's front door
  never hands out installation tokens.

- Idle Quark Clusters go to sleep after `CLUSTER_IDLE_TIMEOUT` (10 minutes) and wake on demand: a
  page load or Resume wakes the Cluster, an open tab doesn't keep it awake, and an issue tracker's
  webhook waits up to 90 seconds for the Cluster to wake.

- New project in Quark Cloud takes GitHub repositories and clone URLs only, with no local folder or
  workspace folder, and names the project after its first repository until you type a name. On a
  person's first visit, Quark Cloud links the GitHub App's installation on their own account to
  their org. On the local Quark Cluster, `QUARK_CLOUD_GITHUB_APP_ID` and
  `QUARK_CLOUD_GITHUB_APP_KEY_FILE` in `deploy/k8s/.env` give Quark Cloud the App's id and key for
  repo tokens.

- Quark Cloud makes each person a personal Cluster on the local Quark Cluster. Sign in at
  `http://quark.localhost:8091` in a browser, and Quark Cloud has workspace-gateway start a core in
  its own actor, which registers by itself; the Cluster's app then opens at `/dp/<id>/`.
  workspace-gateway's cluster listener is the front door: it routes `/dp/<id>/` to that Cluster's
  core, trading the browser's session cookie for a short user token, and sends everything else to
  Quark Cloud. quarkd's hosted app runs under a base path, and quark-control accepts http core
  addresses on this machine.

- Quark Cloud runs on the local Quark Cluster: `just kind-up` in `deploy/k8s` deploys quark-control
  and Postgres, and `just kind-open` serves it at `http://quark.localhost:8091`. Without a GitHub
  OAuth app it signs in one dev identity (`QUARK_CONTROL_DEV_IDENTITY`), allowed only for a Quark
  Cloud on this machine. Clients accept `http://*.localhost` Quark Cloud addresses.

- `deploy/k8s`: a local Quark Cluster on Kubernetes (kind, with gVisor actors), from a copy of
  quark8s. `just kind-up` builds Quark from the checkout and runs it in a workspace actor, beside
  any quark8s cluster on the same machine (`deploy/k8s/VENDORED.md`).

### Removed

- The `quark-subcoordinator` crate (slice 7 sub-coordinator homes, never wired into quarkd): Project groups
  replace firstmate's second mates. `docs/engine/sub-coordinators.md` is now `runtimes.md` (quark#614).

### Security

- Tokens, keys and passwords no longer reach Quark's logs. Everything `quarkd`, Quark Cloud and its services log, the
  findings `quarkd diagnose` and `triage` report, and the logs of gate checks go through a redactor first. It removes
  what looks like a secret, and the exact values of the secrets Quark holds.
- Secrets that agents print or people paste are redacted in the transcripts, side chats, questions and delivered
  messages Quark keeps. What was saved before stays as it is, and so do saved terminal screens and the agents' own
  session files.
- The desktop app no longer puts its sign-in token in the address of its live updates and shells, where any server on
  the way may log it. It still does with a Quark Cloud that is not updated yet.
- QuarkBar no longer keeps replies in a file under `~/Library/Caches`, where Quark Cloud's sign-in tokens ended up, and
  deletes the file older versions left. Quark Cloud also tells clients to keep none of its API's answers.
- On AWS, invitation codes stay out of the edge's access log, and the firewall no longer keeps samples of requests.

### Fixed

- After a Quark Cluster is restored from a snapshot, open apps show its changes again. They took its events for ones
  they had already seen, so a project that was set up since still showed "Setup failed", outside its program office.
- Moving a project with many decisions no longer stops on "serialization failure" while its issues are imported: the
  decisions follow the issues, and an import that meets another writer runs again (quark#614).
- A message sent to a working coordinator no longer shows twice for a moment.
- Quark Cloud's edge and gateway keep the desktop app's sign-in token out of their access logs. The app sends it in its
  live updates' address, and each token works for 15 minutes.
- The app notices when its live updates have stopped without the connection closing, and catches up by itself. Before,
  messages and worker status could stay hours out of date until the app was relaunched.
- A program office sees which teams have not reported since it last messaged them, and asks again instead of waiting for
  an answer that is not coming (quark#614).
- On a Quark Cluster, a second project with the same repo could not be set up ("already cloned from https://…, not
  git@…"), which stopped a group from moving there. Moving again now also retries a project whose setup failed
  (quark#614).
- A device that loses its connection while Quark Cloud renews its sign-in stays signed in. Before, the next renewal
  counted as a stolen sign-in, and the person had to sign in again.
- Moving a large project or a group to Quark Cloud no longer fails when it takes longer than a minute, and moving again
  after it stopped part way also finishes the settings and dispatch rules (quark#614).
- Messages to a coordinator arrive whole: a program office's message to a team, a team's status report and any other
  inbox message woke the coordinator with only its first line, so teams saw an empty message (quark#614).
- "Plan a split" and "Plan it…" ask the coordinator for a plan the review screen can show and apply, so it no longer
  settles for a document of its own. A long split plan can come from a file in its workspace (quark#614).
- A split or a hand-over no longer stops on an issue whose child stays behind, and a split plan says which issues it parts
  from the issue above them (quark#614).
- A picture opened from a diff while its other version was still loading could stay blank.
- An issue that waits for one in another project is held once: a split could hold it twice, and only one hold cleared
  (quark#614).
- Switching to Local sticks while Quark Cloud is still answering; a late answer used to move the window back or mark
  Local as signed out (quark#669).
- Side chats can search the workspace with grep, rg and find, which were refused before (quark#615).
- The worker panel's Changes and Transcript work for workers on worker hosts; both were empty (quark#607).
- After deleting a runtime on Quark Cloud you can start a new one, and one whose core restarted before it registered can
  be started again (quark#570, quark#576).
- A number in a worker's status line ("starting from PR #226") no longer makes a pull request entry in the task's own
  repository by itself. Quark looks it up on GitHub first and records it when it comes from the task's own branch or
  commits, or when a `done` opens with it (`done: PR 100`) and it exists; otherwise it looks for one on the task's
  branches, so such a task no longer finishes with its pull request untracked. An entry GitHub says does not
  exist is marked not found and closed, so it no longer holds its task in review, and any entry can be taken out of
  Quark: Remove on its page, `DELETE /v1/pull-requests/{id}`, or the coordinator's `remove_pull_request` (quark#687).
- quarkd built from source no longer overflows its stack and aborts, on every start, when a finished task has a learning
  that names no files. Reading a task's changed files (and running `gh`) kept a 64 KB buffer on the stack, copied at
  every level of an unoptimized build; it is now on the heap.
- Two orgs made on Quark Cloud at the same moment with the same name both succeed; one used to fail with an internal
  error.
- Quark Desktop and QuarkBar built from source no longer ask for the macOS login password every few minutes. Builds
  without a team's signature keep the Quark Cloud sign-in in `dev-secrets.json` (0600) beside the connection list
  instead of the Keychain; sign in to Quark Cloud once more after updating. Signed releases still use the Keychain.
- Artifacts from workers on worker hosts reach the Project's library. quarkd looked for the file on its own disk; it now
  reads it from the worker's host, for the `artifact` tool and for `artifact [path=...]` status lines. The file is copied
  as soon as the line is read, so one git ignores is not lost when the worktree is given back, and a line that can't be
  published is reported to the worker and in the task's messages (`artifact-refused`) (quark#668).
- Dispatch selection no longer waits on the coordinator. A quota-balanced tie goes to the candidate listed first,
  candidates whose quota can't be read are taken in listed order, an ordered rule passes over a candidate with
  unverifiable quota for the next one that reads, and a rule floor that can't be verified falls through to the default.
  When you name an agent for a task, the coordinator starts it on that agent; if it can't run, it asks you instead of
  picking another.
- The coordinator follows the dispatch rules as they are now. Every escalation lists the Project's current rules,
  the classifier's leaning and, for a matched rule, its numbered candidates; `choose_profile` takes `rule` with
  `candidate`, and names an `agent` only when the user named it. Before, coordinators picked from rules and agents
  they remembered.
- A worker no longer does a task's work only to have its push refused. A new task's clone on a worker host checks
  that its branch can be pushed before work starts; when GitHub refuses, the task fails at start naming the credential
  the push went out with (on Quark Cloud, the runtime owner's GitHub sign-in through Quark Cloud's App, or the org's
  installation), the permission it lacks and how to fix it, usually "install the App on the repository's owner". Quark
  Cloud answers `POST /v1/data-planes/{dp}/github-access`.
- On Quark Cloud, Your agents no longer says Connect for an agent that already works from a sign-in kept inside the
  runtime by an earlier Quark. It shows as connected in this runtime and moving to your account. Under Advanced such
  a token can be forgotten but no longer replaced there: sign-ins are kept with the person's Quark Cloud account.
- Someone removed from an org who is invited back gets the runtime they kept with their own agent sign-ins in it again;
  before, the Quark Cluster's edge still treated it as nobody's.
- When you answer a decision that stands in for a worker's question, the coordinator now hears about it as
  an FYI (who answered, the question and the answer). Before, only the worker got the answer, so the
  coordinator could tell you the question was still open.
- A one-time agreement on an agent's screen (IBM Bob's license) is asked as itself, "Accept the IBM Bob license?",
  instead of as the screen's last line ("Press Enter to open the selected license file"). Accepting it on a
  coordinator's screen is now kept for every host too, as it already was on a worker's.

- Quark records a worker's pull request as soon as the worker names it, not only in its final `done` line: a
  `working:`, `blocked:` or new `pr:` status line with a pull request URL, or a short `PR #12` / `repo#12` reference
  to its worktree's repo. Workers also get a `pull_request` tool. A task whose worker is still running is not
  finished by its pull request merging; its `done` sends it to review and the merge lands it from there.
- quarkd also finds a worker's pull requests on GitHub by the branches its worktree had checked out, every 2 minutes
  (`QUARK_PR_DISCOVERY_SECS`, 0 turns it off), so one the worker never names is still tracked.
- Claude Code workers get Quark's worker tools (`report`, `ask`, `learned`, `pull_request`, `done`, ...) as the `quark`
  MCP server, so they report through tools instead of only the status file.
- `just kind-up` deletes the Cluster templates no Cluster is on before pruning images. Each run left the last one
  behind, each keeping a 10 GB image in the local registry, until the VM's disk filled and Quark Cloud's Postgres stopped.
- Workers on a Quark Cluster start cleanly on a fresh machine. quarkd looked for `quark-relay` at the boxd path on a
  Cluster's worker hosts, so it never answered Claude Code's first-run questions there (text style, security notes,
  folder trust, the skip-permissions warning) and the brief's Enter picked "No, exit". Claude Code also gets its
  `ANTHROPIC_API_KEY` approved ahead of "Do you want to use this API key?", and its folder trust and skip-permissions
  warnings are answered on screen when they show anyway; a Codex worker trusts its worktree for the run, as the
  coordinator did; IBM Bob's first-run license agreement is raised as the worker's question (Accept or Decline); Quark
  never accepts it by itself.
- Keys typed after Take over that cannot reach the agent (its terminal has ended) say so on the terminal instead of
  doing nothing.
- The app-wide Dispatch screen scrolls, so every rule can be seen.
- A Quark Cluster's core now keeps its org's GitHub token, so Projects on it use the org's GitHub App for Issues and
  workers. `gh auth login` refused to run because the core's image already sets `GH_TOKEN`, so the core never recorded
  the token.
- Turning on GitHub Issues in a Project on a Quark Cluster no longer fails with "the token can read … but not change its
  issues": GitHub reports a GitHub App's token as read-only on a repository, so Quark doesn't go by that for one.
- Opening a sleeping Cluster no longer ends in a 502 while it starts: the page shows an animated
  Quark loading screen and opens the Cluster by itself once it answers.

- Quark Cloud's welcome page no longer makes a new Cluster every few seconds while making one fails (a Quark Cluster
  whose database is down, say). A Cluster that can't be made is undone on the Quark Cluster and shown as
  `failed`: the page says so and waits for Try again (`POST /start-again`), and the Admin screen shows
  "Couldn't start".
- `just kind-up` removes the images earlier runs built once nothing uses them, and keeps Docker's build cache under
  30 GB (`QUARK_K8S_BUILD_CACHE`). Workspace images are 10 to 12 GB a build, so a few deploys filled the local VM's
  disk and stopped Substrate's Postgres.
- Browser sign-in to Quark Cloud now clears its one-time PKCE cookie. Only the last of its
  Set-Cookie headers was being sent.
- `just kind-migrate` moves Quark Clusters' cores to the image the last `kind-up` built, as it does
  workspaces, so a redeployed Cluster runs the new Quark.
- `just kind-up` builds the local cluster's Go services (the workspace gateway and the GitHub credential
  provider) for the machine they run on. On an Apple silicon Mac they were Intel builds running emulated,
  where Go crashes now and then, which dropped the gateway and agents' credential fetches.

- Quark merges pull requests on GitHub repositories that disallow squash merges (for example a
  rebase-only repository). The guarded merge reads the repository's allowed merge methods and
  picks squash, then a merge commit, then rebase; a `method` on `POST
  /v1/pull-requests/{id}:merge` that the repository disallows is refused before anything runs.

### Changed

- The box at the bottom of every screen starts a side chat about what you are looking at, instead of messaging the
  coordinator. ⌘↩ or **Send to coordinator** still sends it there, and it now waits for the coordinator's turn to end.
- Accounts and the messages about them are named by who is signed in, such as "Claude Code · dana@example.com", and Quark
  Cloud sign-ins by agent and owner (quark#623, quark#628).
- Project Settings has a Connections group for issue tracking and the cloud account, and one-word section names. The
  retired issue sync rules and the GitHub token for worker hosts are gone from it (quark#583).
- Upgrading a runtime on Quark Cloud runs in the background, its core first (quark#602).
- The README and getting-started docs no longer describe the 0.1.0-alpha.1 Mac-only build: Install covers the signed and notarized, self-updating releases (stable vs beta), Linux and WSL, QuarkBar and the Agents tab, and the current coordinator harnesses, and Concepts describes moving a Project to a Quark Cluster on Quark Cloud.
- A runtime on a Quark Cluster keeps no agent sign-in of its own any more. A token or key its owner kept in it for
  Claude Code, Kiro CLI or IBM Bob moves to their Quark Cloud account by itself, within five minutes of the runtime
  starting: the core hands it to Quark Cloud (`POST /v1/data-planes/{dp}/owner-agents/{kind}`, never replacing one
  they already keep there: 409 `exists`), and the account in the runtime then keeps only the placeholder the edge
  swaps, under the same id and pools, so running work and dispatch rules carry on. Adding a token or key account, a
  default account's key or a host token for those agents there is refused (409 `kept_with_account`). Accounts in
  `GET /v1/accounts` say where their secret is kept (`source`: `account` or `runtime`), and the owner's work starts
  under the account's sign-in before any still kept in the runtime.
- Projects in `GET /v1/orgs/{org}/projects` are an admin's all and a member's own, and each project's `owner` is now
  a user (`id`, `name`, `login`, `avatar_url`) rather than an id. A personal sign-in for an agent none of your orgs
  allows is refused (403 `agent_not_allowed`). Opening Quark Cloud goes to the console until the org is set up (for
  its admins) and you have a project, then to your runtime; it no longer starts a runtime by itself.
- A runtime that can't wake says so. When the Quark Cluster is full, the waking page shows "Quark can't wake yet" and
  why, instead of "Almost there…", and the console shows it as "Can't wake" with the reason. On kind, the one worker
  now fits three 3 GiB workspaces instead of two 4 GiB ones, so one runtime with a worker host leaves room for
  another runtime's core.
- A console link to an org you aren't in says so, instead of quietly showing one of your own orgs.
- One runtime per person in each org, holding all their projects. Opening Quark Cloud starts yours if you have none
  (viewers start nothing), and a second is refused. The console's New project opens the Quark app's new-project flow
  in your runtime, starting it first if needed. Runtimes leave the Projects page: yours are on You, and admins see
  everyone's, with system health, under Settings › Runtimes.
- The console's Projects page lists the org's Quark projects, such as Selah, with each one's owner, the runtime it
  lives in and its repositories, and opens your own straight into the Quark app. Each runtime reports its projects'
  names and states (never their contents) to Quark Cloud with its heartbeat. Runtimes are listed below, as Runtimes.
- A project's runtime is its owner's alone: only they get a token for it, as its admin, and only they see Open in
  the console. Others in the org still see it on Projects, and admins can still put it to sleep, upgrade or delete
  it. Projects that several people share come later, as their own feature.
- The console shows only what works: Tools lists the agents that can sign in in a project (Claude Code, Kiro, IBM
  Bob), each with only the ways that work there, and the Clouds section of tools not yet in projects is gone.
  Settings is in the nav for admins only; anyone else opening it lands on Projects.
- The console's Projects page replaces Clusters and its "coming next" placeholder: each Project is a runtime of its own
  on the Quark Cluster. Any member starts one with New project and owns it; its owner or an admin puts it to sleep,
  upgrades it or deletes it. The "Not reported yet" health tiles and the empty Projects column are gone, and
  `/console/clusters/<id>` links still open the project, now at `/console/projects/<id>`. `/` opens your own project
  first, and a member of an org with none is pointed to New project.
- Quark Cloud no longer makes an org and a "Personal" Cluster for whoever signs in. A new person sets up their org
  (and is its owner) or joins one that invited their GitHub login, with one press; someone in several orgs chooses
  one. An org's first Cluster is named after it and made when an admin first opens it; a member of an org without
  one is told an admin starts it. Joining by link opens the org joined, not your first. The console's org switcher
  lists every org you're in and makes a new one.
- The shipped dispatch tiers (Trivial, Standard, Complex, Scout and the default) name no candidates. A new Project gets
  its own copy of the default rules with candidates filled from the agents you have set up, the Project's agent first,
  picked for each tier. Creating a Project needs at least one agent set up (`409 no_agent`), in the app and on Clusters.

- A Quark Cluster stays awake while someone is using its app in a browser or the desktop app: a visible tab with input in
  the last 10 minutes counts as activity, as an agent's work does. A forgotten open tab still lets it sleep.
- `just kind-up` runs only Quark Cloud and its Clusters: it no longer deploys dev-sso (the sign-in stand-in for quark8s's
  own per-person workspaces) or serves them on port 8090, and `just kind-as` is gone. Quark Cloud stays at
  quark.localhost:8091.

## 0.5.0-beta.2

### Fixed

- Moving issues to an external tracker no longer stops at an epic with open children ("cannot
  close …: open child issue(s)"): beads are closed children first. A move that stopped there can
  be run again; it finds the issues it already made and creates no duplicates.

## 0.5.0-beta.1

### Added

- A Project with an external tracker can record its decisions there (Settings › Issue tracking ›
  Record decisions, `decisions: record` on `PUT /v1/projects/{id}/issue-tracking`). Each open
  decision gets one issue labelled `decision` with its brief and options; the issues it blocks
  wait for it; once answered in Quark the issue gets the answer and closes. One way: closing it
  in the tracker does not answer the decision. With or without records, an issue an open
  decision blocks is no longer ready, and a record reads as a decision, not work.

- Quark hears about changes made in a Project's external tracker. It reads the tracker every two
  minutes, and on a Quark Cluster the tracker can call `POST /v1/hooks/issues/{project}` instead:
  Settings › Issue tracking › Webhook (`POST /v1/projects/{id}/issue-tracking:hook`) makes the
  signing secret, kept in the Keychain, and says what to set up in GitHub, Jira or Linear. The
  hook needs no sign-in; a request without the Project's signature gets 404. Either way clients
  get `beads.changed` with op `tracker`.

- A Project can keep its issues in one Linear team (Settings › Issue tracking: team key and a
  Linear API key, kept in the Keychain via `PUT`/`DELETE /v1/projects/{id}/linear-token`, else
  `LINEAR_API_KEY`). Ids are Linear identifiers (`ENG-12`); status follows workflow state types
  with an optional per-status mapping; Urgent…Low priorities; types as labels (Bug, Feature,
  epic, chore); waits-for and related as issue relations; parents as Linear parents. Writes go as
  the key's owner with the co-author footer for agents. Issues move to and from Linear with the
  same one-time migration.

- A Project can keep its issues in one Jira Cloud project (Settings › Issue tracking: site,
  project key, Atlassian account email, and its API token, kept in the Keychain via
  `PUT`/`DELETE /v1/projects/{id}/jira-token`). Ids are Jira keys (`QRK-12`); status follows
  status categories through workflow transitions, with an optional per-status mapping;
  priority uses Highest…Lowest; waits-for is a Blocks link, related a Relates link, and the
  parent the issue's parent. Writes go as the token's account, and an agent's writes carry the
  co-author footer and a `quark.authorship` issue property. Issues move to and from Jira with
  the same one-time migration as GitHub Issues.

- Settings › Issue tracking moves a Project's open issues to GitHub Issues, or back to built in,
  once (`POST /v1/projects/{id}/issue-tracking:migrate`, with a `dry_run` preview). Each issue
  is created in the new place with its status, labels, waits-for and parent links, tasks working
  on it follow it, and the issues left behind are closed with a link (an external tracker's only
  with `close_source`). A move that stops part way can be run again without duplicates; issues
  the old sync mirrored are matched, not copied. Decisions stay in Beads.

- A Project can keep its issues in one GitHub repository's Issues instead of its Beads database
  (`GET`/`PUT /v1/projects/{id}/issue-tracking`, `POST .../issue-tracking:check`). Quark then
  lists, files, claims and closes issues there (ids like `quark#42`; status and priority as
  `status:*` and `P0`–`P4` labels; waits-for as GitHub issue dependencies; parents as
  sub-issues), using the Project's GitHub token. Decisions and memories stay in Beads. Switching
  is refused while the current tracker still has open issues; they move with a migration.

- A Project's issues are read and written through one issue provider, so external trackers
  (GitHub Issues first, then Jira and Linear) can replace the built-in Beads issues later. New
  `/v1` writes: `POST /v1/projects/{id}/issues`, `PATCH .../issues/{issue_id}` (fields, status,
  comment, or `close` with a reason), `POST .../issues/{issue_id}/comments`, and
  `POST`/`DELETE .../issues/{issue_id}/links`. The coordinator files and changes issues with its
  new `issues`, `issue`, `create_issue` and `update_issue` tools instead of `bd`; what it writes
  names it as co-author on the Project owner's behalf.

- A hosted quarkd (`--hosted-listen`) can check an OIDC ID token on every request
  (`--hosted-oidc-issuer`, `--hosted-oidc-audience`, optional `--hosted-oidc-email`), or be told
  with `--hosted-trust-gateway` that the gateway in front does. With neither it now warns; a later
  release refuses to start. See [Hosted listener](docs/engine/hosted-listener.md).

- **Client connections.** Each window can work against this computer's quarkd, a hosted
  quarkd or a Quark Cluster through Quark Cloud. The status bar holds one connection switcher
  (this computer's daemons, then each Quark Cloud's Clusters, asleep or signed out shown), and
  New window opens a second window on its own connection. The desktop app, QuarkBar and the CLI
  share one connection list (new `quark-client` crate and QuarkKit store, secrets in the login
  Keychain). Drafts, panels and other client state are kept per connection, and a Cluster's
  expired sign-in asks again on a 401. QuarkBar lists signed-in Clusters with what waits on you;
  clicking one opens it in its own window.
- Device sign-in for clients with no browser (RFC 8628): `quarkd connections sign-in` shows a
  code to approve in the app's Quark Cloud panel (Sign in another device, or a `quark://device`
  link). `quarkd connections list`, `sign-out` and `check` round out the CLI.
- Every backend advertises its capabilities on `/v1/health` (`shells`, `local_paths`,
  `secrets`), and the app hides what a connection does not serve: a Quark Cluster has no
  terminal drawer, local Open in apps or updates. A hosted workspace mode handles sign-in
  expiry (401) and sleeping workspaces (503, woken with `X-Quark-Wake`). The project header gets
  an Open button for VSCodium or Finder.
- Project shells (the terminal drawer, Ctrl+\`) run in the PTY supervisor, belong to a Project
  (`/v1/projects/{id}/shells`) and stream on their own WebSocket outside the event log.
- Side chats can run read-only `git` and `gh` commands (log, show, diff, `gh pr view/diff/checks`
  and similar) in the project workspace, so they can read PR diffs and history. Writing stays
  denied.
- Issue drafting in the New issue drawer runs in a hidden side chat instead of the coordinator's
  main conversation.
- Dispatch rules editor: each rule is one row, with ordered candidates as a chain of chips or
  quota-balanced ones as a pool; a chip opens a popover with harness, model picker, effort,
  account and quota floor. `GET /v1/harnesses/{id}/models` lists each harness's models from
  every enabled account.
- Quark Cluster groundwork: token accounts (a harness account that signs in with a kept token),
  installation tokens from the Quark GitHub App, cloud commits authored as the Project's
  accountable owner (`PUT /v1/projects/{id}/owner`, else the App's bot), a data volume that
  outlives the core, workers placed only on worker hosts, and Hosts showing each worker on the
  host it runs on.
- The status bar shows workers running and queued, the account with the least quota left, and
  the quarkd version; "engine native" is gone.
- CONTRIBUTING.md, Developer Certificate of Origin sign-off check on pull requests, code of
  conduct and security policy.

### Changed

- Issue labels in GitHub use GitHub's own `bug` and `enhancement` and single names for the rest:
  `epic`, `chore`, `in progress`, `blocked`, `deferred`, `P0`, `P1`, `P3`, `P4` (a task and P2
  have none); Jira and Linear use `blocked` and `deferred`. Labels from earlier builds and the old
  sync (`status:in-progress`, `type::feature`, `priority::high`, `task`) still read right.
  Settings › Issue tracking › Labels (`POST /v1/projects/{id}/issue-tracking:relabel`, dry run
  first) replaces them on every issue and deletes them from the repository.

- The app says Quark Cloud and Quark Cluster for the remote deployment. In the cloud, the update
  banner says the update is this computer's.
- Side chat briefs show a Drafting card at once, and how a brief is sent is one choice beside
  Send.

### Deprecated

- Per-repository issue sync rules (Settings › Issue sync) are being retired in the next release
  in favour of Issue tracking. They still run for built-in tracking and never for an external
  tracker.

### Fixed

- A Kiro coordinator that Kiro had moved to a fallback model after a refusal now resumes on its
  chosen model: before relaunching, quarkd clears the fallback record and sets the session's own
  model (`session.json`) back to the chosen one, since Kiro resumes on those over `--model`. The coordinator header shows the model actually running when it differs from the
  chosen one.
- IBM Bob workers start again when the PTY supervisor's environment holds an old
  `BOBSHELL_API_KEY`: a key launch now clears Bob's other key variable instead of letting Bob
  refuse to start ("the program has exited").
- The PTY supervisor no longer runs out of file descriptors ("Too many open files" on a worker
  start). It lets go of viewers that detached from a quiet session within 15 seconds, where it
  used to hold their sockets until the program printed something. quarkd and the supervisor also
  raise their open-file limit from launchd's 256.
- quarkd no longer keeps using a PTY supervisor from an older build after an update or a
  rebuild. It moves the old one aside, starts a fresh one of its own build for every new
  worker and shell, keeps the old one's running sessions reachable, and stops it once nothing
  runs in it.

- A done task's issue closes even when an open issue still blocks it, and one refused close no
  longer stops the Project's other task issues.
- Removing a repository skips checkouts git no longer knows instead of failing with a 500.
- New project lists repositories on a Quark Cluster, where the GitHub App token cannot call
  `user/repos`.
- Effort choices in the candidate editor read whole instead of cutting off.
- Status bar icons keep their size instead of squeezing into dots in WebKit.

## 0.4.1

### Fixed

- A Kiro coordinator's decisions show as cards in its conversation again, and its published
  artifacts as library cards. Kiro records every MCP call as a generic `tool_call`, which hid
  `ask_user` and `publish_artifact`; the Kiro transcript now unwraps them to the real tool, and
  the app reads decisions already stored in the old shape, so earlier ones show as cards too.

## 0.4.0

### Added

- Each Project has a **library** of artifacts: plans, reports, diagrams, data, images, files and
  interactive HTML pages that agents and people publish. Every artifact lives under `library/` in
  the Project repo, one git commit per version (images, binaries and files over 5 MB through Git
  LFS), with an index in `quark.db` rebuilt from git at start. Workers publish with the `artifact`
  tool and the coordinator with `publish_artifact`, `artifacts` and `read_artifact`; `/v1` has the
  matching routes. In the app:
  - a **Library** tab on each Project (cards or list, pinned first, filter by kind and maker,
    search, archive, add a file), and an artifact opens in a panel beside the coordinator or
    full size, by kind: Markdown prose, data as a sortable table, images, SVG, code;
  - versions: a picker, compare any two through the diff view, restore an old one, and edit a
    text artifact (a save on a stale version keeps your text and offers to save over it). An
    agent's republish within 2 minutes with no note amends its newest version;
  - HTML pages run live in a sandbox origin that blocks network, forms, popups and framing, and
    Mermaid diagrams (`.mmd` files and `mermaid` blocks) are drawn;
  - comments anchored to a quote, sent to the coordinator or to the artifact's worker, who can
    resolve them;
  - an all-projects **Library** (`#/library`) that searches every Project, and pinned artifacts on
    Overview.
  `git-lfs` joins Setup's external tools.
- Pull requests can merge into branches other than a repo's default branch. A per-repo switch,
  **Merging into other branches** in a Project's settings, lets a PR based on an integration or
  release branch go through the full guarded merge (rebase, gates, guardrail) on that branch and
  count as landed there; local folders are listed too. See
  [Merging into other branches](docs/engine/verify.md#merging-into-other-branches).
- A task can open several pull requests, including a stack where each is based on the one below.
  Workers name every one when they finish, the PR center tracks each and links it to the task, and
  the task (and its issue) is done only once all of them land. Merging goes from the bottom up: a
  stacked pull request's merge waits for the one below, which the PR view and the worker's PR tab
  show. See [Several pull requests per task](docs/engine/verify.md#several-pull-requests-per-task).

- Workers that stall now carry on by themselves. When a worker's turn stops on a connection error
  (Kiro's "Your connection was interrupted", Claude Code's "API Error: Connection error", Codex's
  "stream disconnected") or the Mac slept or restarted under it, Quark asks it to carry on, waiting
  1, 2, 4 and 8 minutes between attempts. One that keeps stalling is marked unhealthy and its task
  blocked, which wakes the coordinator. See
  [Stalled workers](docs/engine/supervision.md#stalled-workers).
- A task can name the issue it works on. Quark claims the issue while the task runs, closes it
  with "Landed in <PR>" when the work merges, and puts it back to open if the task is cancelled.
- The coordinator keeps your memory review queue. It sorts what it observes into issues,
  decisions and memory, can propose revising or forgetting a memory as well as adding one, sees
  the queue (`memory_proposals`), and can reword, merge, file as an issue or withdraw any open
  proposal, its own or a worker's, before it reaches you. You still accept every memory. In the
  Memory screen a proposal that is really work can be **filed as an issue** in the Project's
  Beads database instead of rejected.
- A coordinator's compaction shows as a card with the summary the harness carried forward
  (Claude Code, Codex, Bob and Kiro), and while a compaction Quark started is running the
  conversation ends in a **Compacting the conversation** row and the header says
  **Compacting · 12s**; messages you send meanwhile wait until it is done.
- A Kiro coordinator's context use is tracked from Kiro's own usage percentage, so its header,
  popover and automatic compaction work like the other harnesses'.
- Credentials are kept per account and per Project. An account can hold a host token (Claude
  Code's `claude setup-token`) and a Project a GitHub token, both in the Keychain and managed in
  the app. See [Credentials](docs/engine/credentials.md).
- Remote workers (Phase 6 proof of concept): workers can run on registered worker hosts,
  starting with boxd machines, driven by the local quarkd over a `quark-relay` stream. quarkd
  installs the relay, passes credentials in a 0600 env file, reads workers' status files on the
  host, and lets a machine sleep while its workers only wait in review, waking it for a message.
  Off unless a worker host is configured. See [Remote workers](docs/engine/remote-workers.md).
- Antigravity CLI workers answer the start-up trust question themselves, and its unnumbered
  menus become questions you can answer.

### Changed

- Worktree pools live in `~/.quark/worktrees`, and idle slots are swept: a returned slot no
  longer keeps its build output on disk until the host runs low. Old `~/.treehouse` pools are
  drained, not moved. See [Worktree pool](docs/engine/worktrees.md#where-quarkd-keeps-pools-and-the-sweep).
- A project's icon and colour show everywhere it is named (header, All projects, Library,
  decisions, pull requests, dock, palette), not only in the left list.
- The Quark Systems design system is vendored in [docs/design-system](docs/design-system/README.md):
  the brand book, design tokens (`tokens.json`, `tokens.css`, mapped to the app's
  `styles.css`) and reference components, including the artifacts library's parts.
- Tables in transcripts size to their content and scroll sideways only when they must, and the
  coordinator's column grows with the window up to 1400 px.

### Fixed

- A coordinator on Codex is compacted again. Quark typed `/compact` with what the summary must
  keep, and Codex, whose `/compact` takes no instructions, sent the line to the model as an
  ordinary message: the model answered with a summary, nothing was compacted, and the context kept
  growing (one coordinator went from 101k to 212k tokens over two weeks, with a wrap up and a
  "compaction" each time it was full). Codex now gets a bare `/compact`, like Kiro. Quark also
  checks every compaction in the coordinator's session log, for all harnesses: a command that did
  not compact is typed once more, then given up with a warning in quarkd's log, and the wrap up
  and the command no longer go in while a wake or a message from the user is on its way. See
  [Compaction](docs/engine/coordinator.md#compaction).

- Terminals use xterm.js 6.1.0-beta.340 with addon-webgl 0.20.0-beta.333, which keeps a wiped glyph
  atlas from being reused after a GPU reset (the fix #339 worked around) and frees a closed
  terminal's WebGL context, so opening and closing many terminals no longer blanks a live one.

- Workers are told never to search the home folder or the whole disk. A Kiro worker's `find ~`
  made macOS ask for Desktop, Documents, Downloads, Photos and Full Disk Access in QuarkBar's
  name, since workers run under the terminal helper QuarkBar's quarkd started.

- Only one QuarkBar runs at a time. With a build from source and an installed Quark on the same
  Mac, opening Quark or clicking a notification started a second one; now the newer build stays.
- A pull request no longer gets stranded when its task was cancelled or failed: Quark merges it,
  a merge on GitHub counts, and the task is done once it lands. When the PR below a stacked one
  is closed without merging, the upper PR is flagged instead of retargeted onto main.
- Tasks that worked on another task's pull request (a review, a rebase, a fix) finish again
  when it merges, instead of going back to In review.
- Kiro workers are nudged after the network errors Kiro reports when a Mac sleeps under them
  ("Kiro cannot reach the network" and two others).
- Several steering messages sent to Kiro during one tool call show as separate messages in the
  transcript instead of one raw envelope.
- A repo removed from a Project leaves the coordinator's context: its instructions'
  Repositories list is rewritten, and a firstmate-era clone no longer adds its `AGENTS.md`.
- The sidebar's "N workers" counts only unfinished workers.

## 0.3.2

### Added

- You can see how sessions use the Project's memory over time. `memory.primed` events record each
  time a coordinator's session or a new worker is given the memory (how many memories were shown,
  and their size), and `memory.read` events record each memory a worker asks for. See
  [Memory use](docs/engine/event-log.md#memory-use).
- Workers now get the Project's memory. A new worker's instructions end with a list of what the
  Project has learned (each memory's key and first line), and the worker can read one in full
  with the `recall` tool or `curl -s "$QUARK_MEMORY_URL?key=<key>"`. Workers still use the
  repo's own Beads database for the repo's issues and memories; the Project's stays separate.
- A pull request's Diff tab has a tree of the changed files beside the diff, as on GitHub:
  folders first, a mark for each added, modified, deleted or renamed file, a filter box, and a
  Viewed box per file that collapses it and is kept per pull request. Clicking a file scrolls
  the diff to it. The tree can be hidden.
- A conflicting pull request now shows which files conflict. quarkd works it out with a trial
  `git merge-tree` in the Project's clone, without moving any branch or working tree
  (`GET /v1/pull-requests/{id}/conflicts`); the file tree marks those files and the diff counts
  them.
- The coordinator can steer a worker now, without waiting for its running tool to finish:
  Quark interrupts the worker's turn, then sends the message as its next prompt. It is
  `interrupt: true` on the coordinator's steer tool and on `POST /v1/tasks/{id}/messages`.

### Fixed

- Answering an old question from a cancelled task no longer brings its worker back. Cancelling
  a task now withdraws its open questions, and the decision log records each as withdrawn
  because the task was cancelled. An answer to a question whose task is cancelled, failed or
  done is refused with `409 task_ended` ("The task was cancelled, so its questions are closed
  and nothing was sent.") and never reaches a worker. A cancelled task now shows as
  **Cancelled** (task state `cancelled`), not Failed, and never appears under Needs you; Failed
  again means the worker or the engine failed. Tasks cancelled before this release show as
  cancelled after the upgrade, and their leftover questions close.
- Worker terminals no longer lose most of their text after a GPU reset. When WebKit's GPU
  process restarts, the glyph atlas that open WebGL terminals share is wiped; the terminal's restored WebGL context took that wiped atlas back, so every character
  drawn before the restart showed blank (keeping its layout and colors) until the app restarted.
  The app now rebuilds the shared atlas whenever a terminal's WebGL context comes back.
- A coordinator with many memories now starts its session with all of them. Claude Code shows
  only a short preview of a session-start hook's output over about 10 KB, so a Project with
  about 20 memories reached its coordinator with only the first few. The coordinator now starts
  with your standing rules in full and every other memory as one line, and reads the rest with
  `bd recall`.
- What a worker learned now reaches your memory review. A worker's `learned` report, from its
  status file, its MCP `learned` tool or its hook, was recorded as a plain note, so it never
  became a memory proposal and only the coordinator's own `remember` calls did. Learnings
  recorded before this fix stay notes; only new ones are proposed.
- A wake no longer goes into a coordinator that is in the middle of a turn. When a worker
  finished or asked something while you were talking to the coordinator, or just after Quark
  typed it a note, the wake was typed into the running turn. The harness took it its own way
  (Claude Code handed it to the running turn and never logged it as a message), quarkd logged
  `wake typed but not confirmed`, and the turn's end was counted against the wake. The wake now
  waits for that turn to end, as a queued message does, and your queued message goes in first.
  A wake and a message sent at the same moment are also typed one after the other instead of
  into the same input box, and a message Claude Code queues during a turn counts as delivered.
- QuarkBar no longer sets off macOS prompts for Desktop, Documents, Downloads and other
  protected folders. quarkd, started by launchd in `/`, ran harness CLIs for quota, version
  and model checks there, and Antigravity's `agy /quota` indexes its working directory, so
  each check walked the disk. Those checks now run in an empty temporary directory, and
  quarkd itself leaves `/` when it starts.
- Dispatch ranks Antigravity CLI workers by their quota. A worker on a Gemini model is bounded
  by Antigravity's Gemini windows and one on a Claude or GPT model by its Claude/GPT windows,
  instead of being left unranked with "no applicable quota row for provider agy".
- `apfs_sharing = "fresh"` shares files again on macOS 27. macOS stamps every file a checkout's
  git writes with the `com.apple.provenance` extended attribute, and the sharing pass kept any
  file carrying an extended attribute, so a new worktree shared nothing with the primary
  checkout. That one attribute no longer keeps a file; any other still does.
- Standing approval no longer leaves a green pull request unmerged after a forge read fails.
  A merge refused with "could not read whether … contains main's tip" was never tried again
  until quarkd restarted. The merge now reads the forge again before it refuses, says which
  read failed and why, and standing approval tries the same head again later. Merge steps that
  end on their own (a rebased head waiting for its checks, checks still running, main moving
  under the gates) are logged as information instead of warnings, so `quarkd diagnose` and
  triage no longer report them as trouble; one that keeps failing still is. The merge guard's
  own warnings now reach quarkd's log.
- A trigger rule or channel whose command runs `quarkd` now runs the daemon's own executable,
  whatever path the rule names. A daily `quarkd triage` rule that pointed at an old build read
  the home with a quarkd older than the one running it, and filed "quark.db was last opened by
  a newer quarkd than this one" every day.
- `quarkd diagnose` and `quarkd triage` refuse a home that a newer quarkd has moved past what
  they can read, and exit 1, instead of reporting on it. A `quark.db` at another schema that
  they can read is named at the top of the report and is no longer a finding, so triage files
  no bead for it.
- A worker's terminal no longer freezes after a burst of output it could not keep up with.
  `quark-ptyd` buffers 1024 chunks of a session's output per viewer; a viewer that fell further
  behind asked for a repaint of the screen, the repaint pushed out the chunk the viewer was
  about to read, and it asked again, without end: the terminal showed nothing more until it
  was attached again, and `quark-ptyd` kept a core busy repainting. The viewer now skips to
  the end of what is buffered before it asks. The fix takes effect when `quark-ptyd` restarts.
- IBM Bob agents start again on a machine whose environment sets `BOB_API_KEY`. From Bob 2.1,
  Bob refuses to start when `BOB_API_KEY` and `BOBSHELL_API_KEY` differ, and Quark set the
  account's key under `BOBSHELL_API_KEY`, so every Bob coordinator and worker exited at
  startup and the coordinator was restarted forever. Quark now sets `BOB_API_KEY` only.

## 0.3.1

### Added

- The Antigravity CLI (`agy`), Google's current CLI, can run a project's coordinator. Pick
  **Antigravity CLI** as the project's agent in Settings. Quark wires its tools, prompt and turn
  end through the coordinator workspace's `.agents/` folder. agy workers now report busy and
  turn end through hooks instead of the terminal screen, answer agy's folder-trust question on
  their own, resume their conversation, and show their transcript and token use. Their hooks
  are one named entry, `quark-worker`, in `~/.gemini/config/hooks.json`, which does nothing
  outside a Quark worker. Gemini CLI keeps working as a worker.

### Changed

- Codex, Kiro CLI, IBM Bob, Grok Build, Rovo Dev, Antigravity CLI and Oh My Pi show their
  vendors' published icons instead of monograms, and Muse Code shows Meta's symbol.

### Fixed

- A message or wake sent while a Kiro CLI coordinator is working shows as what was sent, not
  wrapped in Kiro's live-steering note, and Kiro's steering reports stay out of its replies.

## 0.3.0

### Install

Quark 0.2.0 offers 0.3.0 on its own. Otherwise download `Quark_0.3.0_aarch64.dmg` and drag
Quark to Applications.

### Added

- Kiro CLI can run a project's coordinator. Pick **Kiro CLI** as the project's agent in
  Settings. Quark writes a `quark-coordinator` agent into the coordinator's workspace with
  Quark's tools and turn end, and leaves `~/.kiro` alone. Kiro's own compaction manages the
  coordinator's context, since Kiro records no token counts.
- App-wide dispatch rules. **Dispatch** in the app menu sets the rules every project follows
  until it saves its own, and new projects start that way. Until they are saved, Quark ships
  Trivial, Standard, Complex and Scout tiers plus a default, with candidates taken from the
  harnesses and accounts available. A project's Dispatch section can copy rules from another
  project or the defaults, and **Reset to defaults** drops its own. The defaults live in
  `~/.quark/dispatch.yaml`.
- A cleared worker's page shows its whole transcript, read only, from its first entry, instead
  of saying only that it was cleared.
- The Agents tab replaces Conversation. The coordinator sits in the middle; a project panel on
  the right has tabs for Work, Needs you, PRs and Activity, plus one per worker you open (its
  terminal, transcript, changes, PR, brief and why this agent, with its message box). Expand
  gives a worker the full width. The coordinator's box takes the open worker as context, and
  Ctrl/Cmd+K focuses it.
- The left list is for getting around: a project is one row that opens its coordinator, with
  what the coordinator has waiting on the line under it. Workers moved into the project.
- QuarkBar and its widgets leave out hidden projects, and the menu groups projects under the
  app's collections when the app does, with Ungrouped last and folded collections as submenus.

### Changed

- A worker's question goes to the coordinator first. The coordinator answers it itself or
  frames it as a decision with its own question, options and recommendation, and your answer
  goes back to the worker. Worker questions already open move to the coordinator on upgrade.

### Fixed

- A coordinator's message shows once in the chat. Its reply already showed there, and
  `tell_user` added a second copy; `tell_user` is retired, and a session that still calls it is
  told to say it in its reply instead.
- A pull request the coordinator opened from its own shell is tracked: it shows in the PR
  center, and its merge wakes the coordinator instead of leaving it waiting on you.
- A merge counts as landed only once it reaches the default branch. A pull request stacked on
  a branch that had already merged no longer finishes its task; the coordinator is woken to land
  the change, and Quark refuses to merge a pull request on an already-merged branch.

## 0.2.0

Quark now updates itself, and the Mac build is signed and notarized. This release collects
0.2.0-beta.1 to beta.7 (listed below) plus the changes in this section.

### Install

Download `Quark_0.2.0_aarch64.dmg` and drag Quark to Applications; macOS opens it without a
quarantine warning. A beta on either channel offers 0.2.0 on its own. From 0.1.0, which
predates the updater, install it by hand once; from here on Quark updates itself.

### Fixed

- IBM Bob reads its API key from `BOBSHELL_API_KEY`, but Quark passed it as `BOB_API_KEY`, so a
  key set on a Bob account never reached Bob: workers signed in from whatever the daemon's own
  shell held, and quota was readable only when `BOBSHELL_API_KEY` happened to be exported for
  quarkd itself. Without a reading, dispatch cannot rank Bob and parks the task to ask which
  agent should run it. Quark now passes the key under the name Bob reads, and the quota reader
  signs in with the key the account keeps in the Keychain, as Kiro CLI's already did — so
  **Use API key** on Bob's Default row in Accounts is enough, whatever started quarkd.

### Added

- A coordinator can be restarted in the same conversation: Settings › Agent › Restart
  coordinator, for a harness that stopped taking input. API:
  `POST /v1/coordinators/{id}:restart`.
- A prompt on the coordinator's screen (such as IBM Bob's outside-the-workspace approval) shows
  in the coordinator pane above its message box, with its choices as buttons, as a worker's does.
- A project's repositories can change after it is created. Settings › Repositories adds a
  GitHub repository, a clone URL or a local folder, and clones it into the project's workspace
  (a project created without one is set up by its first), or removes one. A removed repository's
  clone is set aside in the workspace, never deleted, and removing is refused while work in it is
  on no remote. The coordinator is told either way. API: `POST /v1/projects/{id}/repos`,
  `DELETE /v1/projects/{id}/repos/{name}`.
- A project whose setup failed can be set up again without hunting for the button. The bar at
  the top of the screen keeps its action in a column of its own, so **Retry setup** stays
  visible however many lines the error runs to, and the Repositories step in a new project's
  welcome carries Retry too, beside what went wrong. Whatever cloned is kept and a clone that
  failed leaves nothing behind, so retrying fetches only what is still missing — which is what
  you want when a repository was simply behind a VPN.
- Projects can be put into collections. A project's Settings › Collections says which it is in —
  several, or none — and the left list groups them under a heading, with whatever is in no
  collection under Ungrouped. Projects are ordered within a collection by dragging them, or with
  Alt and the arrow keys, collections themselves are moved with Reorder in a heading's menu, and a
  collection folds shut to its heading alone. Removing a collection asks for its name first, as
  deleting a project does; the projects in it are untouched. **Group by collection**
  in the app menu turns the grouping off and shows every project flat; the daemon keeps both that
  choice and which collections are folded, so every client it serves opens the same way.

- A project can be hidden. Settings › Visibility keeps it out of the left list, All projects,
  decisions, the PR center, next attention and the palette; **Show hidden projects** in the app
  menu brings them back until Quark is reopened. A hidden project's coordinator and workers keep
  running, unlike an archived project's.

- A project can be renamed. Settings › Name takes a new one; nothing moves on disk, since the
  workspace, issues, pull requests and the coordinator's window are all keyed by the project's id.

- An app menu (the gear in the left list's head) with Appearance: System, Light or Dark.
  System follows the computer and stays the default. Updates and Setup moved into it from the
  left list's footer; a dot on the gear says an update is ready.

### Fixed

- Worker terminals are no longer washed out in light mode. The light terminal uses the
  Catppuccin Latte colors, and every cell is held to a minimum contrast (3:1 on light, 4.5:1 on
  dark; half for dim text), which lifts the pale truecolors Kiro and Bob pick for dark terminals.
- IBM Bob 2.1's approval menus are read as screen prompts, unnumbered and with the footer lines
  it draws under them, so a Bob coordinator or worker waiting on one asks instead of sitting stuck.
- Small secondary text (subtitles, labels, timestamps) is crisp and readable in both themes: it
  was drawn see-through at 2.6 to 3.3:1 contrast and now uses solid colors that clear 4.5:1.
  Light mode keeps the system's text smoothing, the terminal draws on a solid background,
  code blocks get light syntax colors, and light status colors follow Quark Design.

## 0.2.0-beta.7

### Added

- A Project coordinator can run on IBM Bob. Quark writes Bob's mode, rules, workspace MCP
  servers and hooks, and reads the coordinator's conversation from Bob's own transcript.

### Fixed

- Global Bob MCP servers are kept out of the Bob coordinator.
- A Bob message is read once when Bob writes a conversation again, so it no longer shows
  twice.
- The coordinator window's header lines up on one centerline.

## 0.2.0-beta.6

### Fixed

- The coordinator conversation fills the window again. On macOS it stayed about 200px wide
  when the window grew, wrapped text drew over itself and cards squeezed into a thin column;
  the transcript and the message box now share one centered column up to 760px wide.

## 0.2.0-beta.5

The first signed and notarized build: Quark.app, QuarkBar, its widgets and quarkd carry
Developer ID signatures, so macOS opens the downloaded app without a quarantine warning.

### Changed

- The coordinator window has a status header, a card-style composer and author lines, and
  messages to a coordinator are queued by quarkd: they can be edited or cancelled before
  they're sent.
- Accounts can be enabled or disabled for Quark; disabling one drains or moves its work.
- A worker's view has one message box instead of three. It writes to the worker or, switched
  (Ctrl/Cmd+K), to the coordinator about that worker; Stop interrupts whoever it points at.
  The worker's terminal is view only until you press Take over, and a permission prompt on
  its screen shows as buttons above the box. New API route: `POST /v1/tasks/{id}:interrupt`.

### Fixed

- Updates no longer stall at "pending" when Quark was downloaded with a browser: the copied
  quark-updater lost the quarantine flag that kept it from starting.
- Codex 0.169's user messages show in the transcript, and unsent ones keep their order.
- Kiro CLI's permission prompts are noticed: its unnumbered menu (`> Allow once`) above the
  `↑↓ to navigate` hint is read like the other agents' numbered ones, so a Kiro worker
  waiting on one asks its question instead of sitting stuck.

## 0.2.0-beta.4

### Fixed

- A coordinator on Codex or Pi stays up. quarkd thought its prompt had changed every time
  it checked, so it closed the coordinator's terminal seconds after each start, and the app
  showed "the coordinator has no live terminal" almost all the time.

## 0.2.0-beta.3

A beta to test updating from 0.2.0-beta.2: Quark on the beta channel offers it on its own.

### Added

- Quark reads quota for OpenRouter, DeepSeek, Z.ai, MiniMax, OpenCode Go, Command Code and
  Xiaomi MiMo (with their API keys) and Alibaba Coding Plan (with `bl`). Pi and OpenCode
  accounts show a row for every provider they are signed in to.

### Fixed

- Harness CLIs installed under a Node version other than nvm's default (IBM Bob, say) are
  found again when quarkd runs from the LaunchAgent: quarkd adds every nvm and fnm Node
  version's bin, and other per-user tool directories, to the end of its PATH. Before, such a
  harness looked uninstalled and its default account and quota vanished.
- A coordinator's shell gets the harness API keys Quark keeps in the Keychain, so commands
  it runs reach the same accounts its workers use.
- A Claude Code coordinator no longer shows as working on a notice Claude Code only wrote
  to its log after a restart.
- Setup's "Signed in to GitHub" check judges each `gh` account on its own: only the active
  github.com account decides it, so a second account or a GitHub Enterprise host that is down
  or timing out no longer reports "not signed in". Broken accounts are named in the detail.
- After an update is undone because the new version didn't start, the updater's log names
  the version that is back in place, not the one that failed.
- The health-check error now says the new quarkd didn't stay up when it answered and then
  died, instead of saying it never answered.

## 0.2.0-beta.2

A beta to test updating from 0.2.0-beta.1: Quark on the beta channel offers it on its own.

### Changed

- quarkd's log records each update check (its result and any offer), each download, and
  each install or rollback it starts.

## 0.2.0-beta.1

The first build that updates itself. A pre-release: it reaches people on the beta channel,
and is how the update path from here on gets tested before 0.2.0.

### Install

Same as 0.1.0: download `Quark_0.2.0-beta.1_aarch64.dmg`, drag Quark to Applications, and
run `xattr -dr com.apple.quarantine /Applications/Quark.app` before the first launch. Quark
0.1.0 doesn't offer this build (it only follows full releases), so install it by hand once;
from here on Quark updates itself.

### Added

- Automatic updates. quarkd checks for a new Quark every six hours and on Check for
  Updates… (in the Quark menu and the menu bar), downloads it and verifies its signature.
  Install and restart swaps Quark.app, restarts quarkd and reopens the apps; running
  workers carry on. If the new version doesn't start within two minutes, the old one comes
  back by itself, and Roll back returns to it by hand. Updates (in the sidebar) picks the channel
  (stable or beta) and whether to download on its own.
- quarkd backs up its databases before an update, and `quarkd backup` takes one any time.
- The app and menu bar say when quarkd is too new or too old for them, by API contract
  instead of version number.

### Changed

- Releases publish themselves once their downloads check out, and the update feed follows.
- The desktop app no longer runs its own updater; quarkd updates the whole bundle.

## 0.1.0

The first stable Quark: the Mac app for Apple silicon, still unsigned (see Install). It is
alpha.3 plus the fixes below, which came out of testing a clean install in a macOS VM.

### Install

Download `Quark_0.1.0_aarch64.dmg` and drag Quark to Applications. The build is not signed
or notarized yet, so before the first launch run
`xattr -dr com.apple.quarantine /Applications/Quark.app` (or right-click Quark and choose
Open). Opening Quark starts its menu bar app and quarkd, and Setup lists anything missing.
Upgrading from an alpha: quit Quark, drag the new one over it, clear the quarantine flag the
same way, open Quark, and choose Restart quarkd in the menu bar so the new quarkd runs.

### Fixed

- Opening a newly installed Quark starts quarkd and puts QuarkBar in Login Items, also on a
  Mac that ran Quark from source before or where another quarkd was answering. QuarkBar
  remembered that setup was done for any build, so it often never turned quarkd on. Now each
  new build sets itself up once, or at the next login if another quarkd was running; Stop
  quarkd still stays stopped until the next upgrade.
- Creating a project on a Mac that never connected to GitHub over SSH failed with "Host key
  verification failed". Setup has a new **SSH to GitHub** check: it adds GitHub's published host
  keys to `~/.ssh/known_hosts` with one button, or says when GitHub doesn't know this Mac's SSH
  key. A clone that fails this way points at the check.
- Quark notifications show the Quark icon, not the old placeholder.
- A notice about a task links to that task.
- The coordinator is no longer woken to pick an agent it was already asked to pick.

### Changed

- Quark reads Claude Code and Codex quota itself; `quota-axi` is no longer needed and Setup no
  longer lists it. The Claude read works when quarkd is started by QuarkBar at login, without
  a Keychain prompt. Codex quota also comes through Pi's Codex sign-in when Codex itself is not
  signed in. `quarkd quota claude` and `quarkd quota codex` print a reading.
- Quark also reads quota itself for Grok, Kimi Code, Cursor, Antigravity and Muse (which
  quota-axi covered) and, new, Gemini CLI and GitHub Copilot. Accounts shows their quota and
  dispatch ranks them; `quarkd quota <provider>` prints a reading. Cursor's editor sign-in is
  read with `sqlite3`.
- A permission prompt on a worker's screen reaches the coordinator as a worker question it
  can answer.
- After a merge, a Project's local clones move to origin's default branch.

## 0.1.0-alpha.3

Installed the same way as alpha.2. After dragging Quark over the old one, run
`xattr -dr com.apple.quarantine /Applications/Quark.app`, open Quark, and choose Restart
quarkd in the menu bar so the new quarkd runs.

### Fixed

- Coordinator chats and worker transcripts open on their newest entries. Before, a chat
  longer than 1,000 messages hid everything newer after the app reloaded.
- The app reads quarkd's version again when it reconnects, so it shows the right one after
  quarkd restarts or upgrades.

### Changed

- The native worktree pool seeds files listed in `.worktreeinclude` and closes the other
  gaps it had with treehouse.
- IBM Bob workers get Quark's worker hooks, and their brief is typed once, after Bob has
  started; a task can report a second pull request.
- Harness API keys for default logins (Kiro too) are kept in the Keychain.
- New Quark icons, and a docs diagram of how quarkd works.

## 0.1.0-alpha.2

A fix build of the first alpha, installed the same way (download
`Quark_0.1.0-alpha.2_aarch64.dmg`, drag Quark to Applications, then right-click and Open,
or run `xattr -dr com.apple.quarantine /Applications/Quark.app` before the first launch so
Quark can start its menu bar app and quarkd).

### Fixed

- Setup and `quarkd doctor` no longer list treehouse unless `QUARK_WORKTREE_POOL` asks for
  it, and they read versions written as `v3.1.5` correctly.
- Terminal text no longer garbles: xterm.js moves to the 6.1 beta with the WebGL atlas fix.
- The README and docs describe installing the Mac app and the native engine as the
  default.

## 0.1.0-alpha.1

The first tagged build of Quark: a Mac app you install instead of building from source.
It is an **alpha**: Apple silicon only, not signed or notarized, and without automatic
updates.

### Install

- Download `Quark_0.1.0-alpha.1_aarch64.dmg` from the release and drag Quark to
  Applications. The build is ad-hoc signed, so macOS quarantines it the first time:
  right-click Quark and choose Open, or run
  `xattr -dr com.apple.quarantine /Applications/Quark.app`.
- Opening Quark starts the menu bar app (QuarkBar), which registers quarkd as a login
  item, so all three come back after a restart. quarkd logs to
  `~/Library/Logs/Quark/quarkd.log`.
- The **Setup** page opens on first run and lists what this Mac still needs: git, tmux
  3.2+, the GitHub CLI signed in, a coordinator harness signed in (Claude Code, Codex or
  Pi), and Beads (bd and Dolt). It installs what it can with one button (Homebrew, npm) and gives the command for
  sign-ins. `quarkd doctor` runs the
  same checks in a terminal.

### What's in it

- **Projects run on quarkd's own engine**, now the default (`--engine stub` remains for
  tests). Each project has a coordinator (Claude Code, Codex or Pi) that plans, starts
  workers in their own worktrees, asks you decisions and merges. Worktrees come from
  Quark's own pool, so treehouse is no longer needed (`QUARK_WORKTREE_POOL=treehouse`
  falls back to it).
- **Workers** on Claude Code, Codex, Cursor Agent, Gemini CLI, OpenCode, Pi, IBM Bob, Kiro
  CLI and more, picked by per-project dispatch rules with quota-aware account pools and
  an optional classifier (System One or Ollama). Workers survive quarkd restarts in the
  PTY supervisor; the fleet check nudges quiet ones and relaunches stuck ones.
- **Decisions**: every question waits in one inbox with options and a recommendation;
  standing rules let the coordinator decide matching cases and log them.
- **PR center**: checks, reviews and changes for every worker PR; guarded merges rebase
  first, and workers hear about conflicts and failed checks.
- **Issues and memory** on Beads (bd and Dolt), with GitHub sync.
- **Project dashboard**: Overview, Metrics (spend, tokens, outcomes) and Settings,
  including the coordinator's context meter, compaction and agent changes with a handoff.
- **Automation**: inbox, triggers and an away policy.
- **Hosts and Accounts**: host health and worktree pools; harness accounts with live
  quota, including Bob coins and Kiro credits.
- **QuarkBar**: menu bar status, notifications when something needs you, and desktop
  widgets (Needs you, Projects, Quota, Hosts).
- **Import from firstmate**: bring firstmate projects, backlog, holds and memory over;
  the firstmate folder is only read.
- **Diagnostics**: `quarkd diagnose` and `quarkd triage` report and file what went wrong
  lately.
- **Bounded data**: housekeeping prunes old host telemetry and retired events from the
  event log, and old notices and finished workers' terminal output from the store, so
  `~/.quark` stops growing without limit.

### Upgrading from a source build

- `~/.quark` now has a format version (`format.json`). The first start of this release
  upgrades a home made by an earlier source build: firstmate's files are moved out of
  project workspaces into `~/.quark/backups/firstmate`, and source clones firstmate made
  under a workspace's `projects/` are linked from `repos/`. A quarkd older than the home
  refuses to start instead of reading it.
- quarkd no longer needs `--engine native`.
- If you ran a separate `~/Applications/QuarkBar.app`, quit and delete it; Quark.app
  carries its own.

### Known limitations

- Apple silicon Macs only; no Windows or Intel build in 0.1.
- Not signed or notarized, and no automatic updates yet: install the next build by hand.
- Account quota for Claude and Codex needs `quota-axi` (optional).
