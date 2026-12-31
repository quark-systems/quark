# Quark glossary

One name per concept, used the same way in every screen, label, empty state and error.
Words under _Avoid_ mean the same thing and must not appear in app copy.
Code identifiers keep their API names (a `Task` is shown as a worker); this file is about what people read.

Adapted from the `CONTEXT.md` discipline of AgentsInTheCloud (MIT, Copyright (c) 2026 Lucas Meijer).

## Places

- **All projects**: the app's home: what needs you across every project, open PRs, and one card per project.
  _Avoid_: dashboard, home screen, projects list.
- **Left list**: the column on the left: projects, each a row that opens its coordinator, with a program office's teams under it (they fold away), then Accounts and Hosts in its footer. The app menu (a gear) sits in its head.
  _Avoid_: sidebar, nav, tree.
- **Inbox**: everything waiting on you across every project, what is running, and what just failed or finished, in three lanes. Decisions, prompts and memories are answered on their cards. **Decisions** is the log of every decision, open and answered.
  _Avoid_: notifications, attention queue, triage.
- **While you were away**: what happened since you last looked, on All projects when you come back: how much and when, then what needs you, what failed and what got done. **Mark as read** puts it away.
  _Avoid_: recap (in copy), digest, morning report.
- **Agents**: a project's home tab: its coordinator in the middle, always, and the project panel on the right. A worker opens here too, as a tab in the project panel.
  _Avoid_: conversation (as the tab's name), chat tab.
- **Project panel**: the right-hand side of the Agents tab. Its tabs are Work (the project's workers by state), Needs you, PRs and Activity (the project's whole run as one timeline: what people said, what the coordinator thought and did, workers, PRs, decisions, memories and issues, with what waits on you answered in place), then one tab per worker or artifact you opened. An open worker can expand to the full width.
  _Avoid_: sidebar, side panel, inspector.
- **Work pane**: a worker's views beside its terminal when it is expanded to the full width: Transcript, Changes, PR, Brief, Why this agent. In the project panel the same views, and Terminal, are tabs over the worker.
  _Avoid_: inspector, drawer, details panel.
- **Dock**: the box at the bottom of every screen but the Agents tab. It asks about what you are looking at: Enter starts a **side chat** about it, answered over the screen; ⌘↩ or **Send to coordinator** sends the coordinator a message about it instead, which waits for its turn to end.
  _Avoid_: chat bar, omnibox, prompt bar.
- **Setup**: the page listing what Quark still needs before it can run a project (tools, sign-ins), with a button for each fix Quark can make itself. It opens on its own the first time something is missing; the app menu reaches it after that.
  _Avoid_: onboarding, wizard, doctor (in copy), naming the machine (this Mac): Quark may run anywhere.
- **System health**: whether Quark can do work right now: the light in the status bar (Healthy, a count of problems, or Workers can't start), the list of problems it opens, and a banner over the screen while something stops new workers, waits on you, or is being repaired. Each problem says what it means for your workers first; host names are only in its detail. The coordinator reads the same list.
- **Couldn't check GitHub just now**: GitHub could not be asked — a rate limit, a server error or no network — so the sign-in is unknown, not missing. No Sign in button, and new workers can still start; Quark looks again soon. Only a real sign-out ("not signed in") asks you to sign in.
  _Avoid_: status page, incidents, outage, doctor (in copy), disconnected (for a worker host being repaired).
- **App menu**: the gear in the left list's head, for what belongs to the whole app rather than one project: Appearance, Group by collection, Show hidden projects, Connections, Updates and Setup.
  _Avoid_: preferences, app settings (Settings is a project's).
- **Appearance**: System, Light or Dark. System follows the computer's setting and is the default.
  _Avoid_: theme, color scheme, dark mode (as a setting's name).
- **Connection**: one Quark this app can show: This computer (always there), one through Quark Cloud, or another address. A window shows one connection at a time; the button at the top of the left list says which and switches it.
  _Avoid_: remote, server, daemon (in copy), This Mac.
- **Code** (to sign in): the eight letters, like `BCDF-GHJK`, that sign one device in to your own Quark, once. Say "Sign in with a code", not "pair", except in the command `quarkd pair`.
- **Connections**: the screen that adds, renames, checks, signs in or out of, and removes connections, and picks which one Quark opens on.
  _Avoid_: connection manager, remote panel.
- **Quark Cloud**: the shared service you sign in to (by its address) to reach your team's Quark Cluster. It holds sign-in, orgs and roles, never a team's code or secrets. Desktop app only.
  _Avoid_: control plane, remote server, backend.
- **Quark Cluster**: one team's own Quark on its servers instead of this computer: a coordinator host and its worker hosts, with the team's projects and secrets. The top of the left list shows its connection's name while the window is on it.
  _Avoid_: data plane, remote, backend.
- **Coordinator host**: the Quark Cluster's always-on host. It runs the coordinators and hands each worker to a worker host. Listed under Hosts.
  _Avoid_: core, server, hub.
- **Deleting**: a runtime whose deletion has begun but not finished: Quark Cloud keeps trying by itself, and the person can try again. It shows as "Deleting", calmly, not an error; only once a try has failed does it say Quark Cloud keeps trying, with the time of the last try.
- **Remove from Quark Cloud anyway**: a Quark Cloud administrator's action, for a runtime that is **Deleting** after a try has failed: Quark Cloud forgets the Cluster even though its deletion has not finished. It cannot be undone, and what may be left in the cloud account is named before it is done.
- **Component catalogue**: the page listing every shared UI part with when to use it (`#/catalogue`).
- **Audit log**: the Quark-wide record of important actions — when, who, on whose behalf, what, on which thing, and how it went — read only by admins of this Quark (on Quark Cloud, by the admin role). It is not proof against tampering: anyone who can reach Quark's own files can rewrite it. Sign-in ids and email addresses appear only on this page, never in addresses, storage, logs or elsewhere.
  _Avoid_: event log, history, activity (that is the Activity timeline).
- **Audit entry**: one recorded action in the **Audit log**: who did it, the **Accountable** person, what was tried, on which thing, and the result — done, failed, refused or requested. An entry whose person was not confirmed by a sign-in (`proven: false`) is shown as "not confirmed by a sign-in", never as a confirmed person.
  _Avoid_: audit record, log line.
- **Accountable**: the one person an action or a piece of work is answerable to: who asked for it, or else the Project's owner. In an **Audit entry**, the accountable person is shown beside who did it.
  _Avoid_: responsible party, owner (the owner is only the fallback when no asker was given).
- **Confirmed by sign-in**: a person was checked by their sign-in service (OIDC, Quark Cloud or a gateway), so their name and sign-in id can be trusted as stated. Shown as "confirmed by sign-in".
  _Avoid_: verified, authenticated (in copy, say confirmed by sign-in).
- **Not confirmed by a sign-in**: a name or id was sent for a person but nobody checked it (for example, a declared person or an agent calling Quark directly). Shown as "not confirmed by a sign-in", never as a confirmed person.
  _Avoid_: unverified, anonymous.
- **Not known how the person was confirmed**: the entry says nothing about how the person was confirmed, so neither confirmation nor its absence is claimed.
- **Retention** (of the audit log): how long audit entries are kept, in days (30 to 3650, or keep everything; one year by default). Shortening it deletes older entries for good at the next daily clean-up, and the change itself is recorded in the log.
  _Avoid_: expiry, purge window.

## People and agents

- **You**: the person using Quark. In copy, address them as "you"; name them only where an answer is recorded ("Answered by Matt").
  _Avoid_: user, captain, operator.
- **Coordinator**: the one agent per project that plans, delegates, asks you and merges. Personas may rename it (first mate); the concept stays.
  _Avoid_: orchestrator, supervisor, manager, lead.
- **Worker**: an agent doing one piece of work in its own working copy. The API calls it a task.
  _Avoid_: task (in copy), crewmate, job, run, session.
- **Harness**: the agent program a worker or coordinator runs (Claude Code, Codex, ...).
  _Avoid_: runtime, CLI, adapter, backend.
- **Own process list**: a worker started with its own list of processes, so it cannot see or signal another worker's processes by accident. It stops accidents between workers, not one that means harm: files and network stay shared. A worker that starts without one although the setting is on says so, with the reason, and runs normally.
  _Avoid_: sandbox, isolated, secure (never promise protection).
- **Accountable**: the one person a task or Project is answerable to, as a snapshot from its first start: the person who **asked** for the work ("asked for this task" / "asked for this Project"), the Project's **owner** when nobody else did (when the task started / when the Project was created), or **This computer** when Quark has no sign-in and no owner. On a Project it says who was accountable when it was created, not who owns it now. A coordinator's own start says "the Project's owner when this agent started": quarkd records the owner at each launch, so after a hand-over the later owner is named, not the one at creation. Shown only where it is looked up (a worker's view, Settings › General); never in task lists or cards. A start list (a worker's "Why this agent", Settings › Coordinator) shows **Accountable** for a start with a person, confirmed by a sign-in or with a proof Quark does not know; a start whose person is only declared, not known, or missing shows as a plain start with no person.
  _Avoid_: owner (that is the live owner, a different thing), responsible party, assignee.
- **This computer**: what a declared person is called, with no sign-in proof, on a Quark used on its own computer. It does not say that a person at the computer did anything: nobody checked, so every local call counts as declared, including one an agent made. Always paired with "not confirmed by a sign-in" — never worded as confirmed, and never shown as if they confirmed anything.
  _Avoid_: the user (when no sign-in proved who), anonymous, local user, you (for a declared person).
- **Started by**: what set work going at its first start — a person, the **coordinator**, an **automatic rule**, an **issue tracker** (named, e.g. GitHub), or **Quark** itself ("Quark · relaunched" and the like, in reader words). A snapshot: a relaunch does not rewrite it. "Not known" covers work from before Quark recorded this, and shows the same way as no record at all. When the same person asked for the work and started it, one line says both. In a start list, **Started by** shows for a start with a person, confirmed by a sign-in or with a proof Quark does not know; a start whose person is only declared, not known, or missing is a plain start, which says when, why (started, relaunched, recovered, woken, …), the agent and the model, and never who started it.
  _Avoid_: created by (for work), triggered by, source (in copy).
- **Plain start**: a start in a start list whose person is only declared, not known, or missing. It shows only when, why, the agent and the model: no person, no "This computer", no **Accountable**, no **Started by**. A start whose person has a proof Quark does not know is not plain: it names the person and says it is not known how they were confirmed. A lone first start (spawn) that is the only start read to the end of the list shows nothing, so a Quark used without sign-in stays quiet on a first start; two or more starts, or one with another cause, show. Decided by the start itself, never by whether this Quark has a sign-in.
- **Confirmed by sign-in** / **Not confirmed by a sign-in** / **Not known how the person was confirmed**: whether a person shown as accountable or as having started work was confirmed by a sign-in (Quark Cloud, OIDC or a gateway), only declared, or the proof is not one Quark knows. An unknown proof claims neither way.

## Work

- **Project**: a goal with its repositories, coordinator, workers and settings.
  _Avoid_: workspace, channel, repo.
- **Program office**: a project other projects work under as its teams. It sets the plan they follow, keeps the memory they share and answers what crosses teams; its coordinator messages theirs and hands them work. Set in a team's Settings.
  _Avoid_: parent, group, umbrella, portfolio.
- **Team**: a project under a program office. Its coordinator reads the office's plan and shared memory and asks the office what crosses teams.
  _Avoid_: child, sub-project, second mate.
- **Split**: dividing a project into teams where it runs; it stays as their program office and keeps what no team takes. The coordinator writes the plan and only a person applies it. Moving a project is separate.
  _Avoid_: refactor, restructure, export.
- **Hand over**: giving chosen issues, memories, library files and copies of decisions to another project that exists. The coordinator writes the plan and only a person applies it.
  _Avoid_: transfer (in the app's words), export, move (that is where a project runs).
- **Merge** (of projects): one project gives another everything it has and is archived.
  _Avoid_: join, combine, fold.
- **Import**: bringing projects, their work and memory over from another tool (firstmate first). Always previewed before anything is written; the other tool's folder is only read.
  _Avoid_: migrate, convert, sync.
- **Archived project**: a project whose coordinator and workers are stopped and which is hidden from the left list and All projects, with everything kept. Unarchive brings it back. Deleting a project removes it from Quark for good; its repositories are never touched.
  _Avoid_: closed, hidden, paused (for projects).
- **Collection**: a named set of projects the left list groups under a heading, set in a project's Settings. A project can be in several, or none; ones in none fall under **Ungrouped**. Projects are ordered within a collection by dragging them. A collection folds shut to its heading alone and opens again; the daemon remembers that, and **Group by collection** in the app menu turns the grouping off altogether, showing every project flat.
  _Avoid_: group (that is a project with its workers), folder, tag, category, workspace.

- **Hidden project**: a project left out of the left list, All projects, decisions, the PR center, next attention and the palette, set in its Settings. Its coordinator and workers keep running, unlike an archived project's. **Show hidden projects** in the app menu reveals them until Quark is reopened.
  _Avoid_: incognito, private, secret, invisible, stealth.

- **Issue**: a piece of work not yet started, tracked in Beads.
  _Avoid_: ticket, bead (in copy), backlog item, card.
- **PR**: a pull request a worker opened.
  _Avoid_: pull (alone), merge request, change request.
- **Stacked PR**: a PR based on another open PR's branch, not the default branch. A worker can open several PRs for one task; a stack merges from the bottom up, and the task is done once every PR landed.
- **Check**: one CI result on a PR. Checks are green, red, running or cancelled. A cancelled check stopped before it finished: it says nothing about the change, is not a failure, and can be run again.
  _Avoid_: build, job, pipeline (in copy), failed (for a cancelled check).
- **Clear**: take a done or failed worker off the board and the left list: its terminal is closed and its working copy given back, and its history is kept. A working copy holding work that has not landed is kept; that worker stays and says why, and **Discard work and clear** throws away its uncommitted changes on purpose (its commits stay on its branch).
  _Avoid_: dismiss, delete, remove, archive (for workers).
- **Changes**: what a worker changed in its working copy, file by file.
  _Avoid_: diff (as a tab name), patch.

- **Worker host**: a machine other than Quark's own that workers can run on (a cloud machine or an SSH host), listed under Hosts.
  _Avoid_: remote, node, server, box, sandbox.
- **Host token**: the token an account's workers sign in with on a worker host, where the account's login on this computer does not reach. Set on Accounts; for Claude Code it comes from `claude setup-token`.
  _Avoid_: setup token (except when naming the command), OAuth token, credential.
- **GitHub token**: the token a project's workers on worker hosts clone, push and open PRs with, set in the project's Settings and used by no other project. Only its last four characters are shown.
  _Avoid_: PAT, access token, credential.
- **Secret**: a value Quark keeps for one project and gives its workers under a variable name. Copy says where each one is: **your Keychain** (a Mac), **the system keyring** or **a sealed file** on Quark's machine (Linux), or **the Quark Cluster's secret store**.
  _Avoid_: credential, vault, local storage, encrypted storage; "Keychain" on Linux.

- **Dispatch** (app menu, under Projects): the app-wide dispatch rules every project follows until you save rules for it; then they are the project's own until **Reset to defaults**. Until you save app-wide rules, Quark's recommended tiers apply: Trivial, Standard, Complex, Scout, and the default for any other task. **Copy from…** fills the editor with another project's rules or the app-wide ones.
  _Avoid_: default rules, global rules, template, inherited rules.
- **Web search**: OpenCode workers searching the web through a **search provider**, one switch for all Projects in the app-wide Dispatch. Off by default; turning it on reaches workers started, woken or relaunched afterwards, and off counts at once. Search words and results stand in the worker's transcript.
  _Avoid_: websearch, internet search, browsing.
- **Search provider**: the outside service web search goes through (Tavily or Exa), one selected at a time, each with its own key kept in the place Quark keeps keys. Its notice and data use come from the provider, never from the app.
  _Avoid_: search engine, search backend.
- **Daily limit** (of web search): the most searches in one UTC day, across all Projects. When it is used up, no more searches happen until the count starts anew. It is not a provider's plan or credits.
  _Avoid_: quota, rate limit.
- **Queue** (a tab of Dispatch): the tasks waiting for a worker and why, who is running on which account, and how many waited over the last hours. **Pause** starts no new worker, for one project or all; running workers carry on. **Workers at once** is the most a project runs at the same time.
  _Avoid_: backlog (that is issues), pipeline, scheduler, concurrency.
- **Cost** (a worker's tab): what each message to the worker cost, step by step to the total, split into Output, New input, Cache writes and Cache reads. A model without a known price says so and is left out of the sum.
  _Avoid_: billing, invoice, waterfall (in copy).
- **Harness defaults** (Dispatch, app-wide): the model and effort each harness's workers start with when no rule candidate, coordinator pick or relaunch names one. Without one the worker's header says **harness default** until the harness reports its model.

## Asking and answering

- **Decision**: a question that waits on you, with its options and the coordinator's recommendation. Lifecycle: asked, answered, acted on, in the log.
  _Avoid_: hold, gate, ask, blocker, prompt, needs-decision.
- **Standing rule**: a decision you turned into a rule, so the coordinator decides matching cases itself and logs each one.
  _Avoid_: policy, standing approval, auto-approve, yolo.
- **Review loop**: Quark judging each push to a worker's pull request and sending failures back to the worker, until a push passes. Off until you turn it on in the project's Settings.
  _Avoid_: verification loop, auto-review, CI (that is the repository's own).
- **Round**: one pass of the review loop on one push, numbered from 1 on each pull request. It passed, failed or could not run. You can accept a change whose round failed; the round stays failed.
  _Avoid_: run, iteration, attempt.
- **Reviewer**: another agent that reads the change in a round. It changes nothing and is on no list of workers; its round links to it.
  _Avoid_: critic, judge, second opinion.
- **Finding**: one thing a reviewer found. A blocking one fails the round; a suggestion is only posted.
  _Avoid_: issue (that is tracked work), comment, violation.
- **Verification driver**: a skill in a repository that says how to launch its app and use it, so an agent can try what a change touches.
  _Avoid_: test script, harness (that is an agent's program), journey (those run without an agent).
- **Verifier**: the agent that uses the app in a round, through a verification driver. Like a reviewer it is on no list of workers.
  _Avoid_: tester, QA, validator.
- **Memory**: what the project learned and agents are told when it bears on their work. Each has a kind (rule, how it works, gotcha, snapshot), a topic and a strength that fades with age, except a rule's.
  _Avoid_: learnings, notes, knowledge base.
- **Charter**: the few rules and facts every coordinator and worker of a project is told first. At most 8 KB; a team reads its program office's before its own.
  _Avoid_: core memory, system prompt, preamble.
- **Curator**: what looks after a project's memory at night: it proposes what to replace, merge, retire, confirm or move to the docs, and a charter. Nothing changes until you accept.
  _Avoid_: cleaner, dreaming, garbage collection.
- **Archive**: the memories agents no longer get, each with why and what took its place. Any of them can be restored.
  _Avoid_: trash, deleted, history.
- **Atlas**: the project's memories as dots, those that say similar things near each other.
- **River**: what the project learned over time, by topic.
- **Lineage**: what one memory took the place of, oldest first.
- **Library**: a project's tab of artifacts, as a grid of cards, pinned first.
  _Avoid_: files, documents (as the tab's name), assets, canvas.
- **Artifact**: a document, page, diagram, image, data or other file that the coordinator, a worker or you put in the library for people to read. It opens beside the coordinator; Expand shows it at full width. Its types: Document, Page (an interactive HTML page, shown sandboxed), Diagram, Image, Data, File.
  _Avoid_: canvas, attachment, asset, report (as the general word).
- **Version**: one saved state of an artifact, numbered from v1. Publishing again adds a version; Restore copies an older one as the newest.
  _Avoid_: revision, draft, snapshot.
- **Comment**: what you write on a version of an artifact, on words you selected, an element you pinned, or the whole thing. Press **Comment** and Quark answers it at once, making the change itself as a new version; you never pick who answers.
  _Avoid_: annotation, note (for the comment itself), feedback.
- **Comment thread**: a comment and Quark's replies, in the artifact's margin level with its spot. Its states: Working, Queued (another thread is rewriting that spot), Done (with the version it made, or Answered), Needs you, Failed, Resolved (folded). You **Reply**, **Resolve**, **Undo** (a new version without its change), **Stop** or **Reopen**.
- **Side chat**: a separate conversation with the coordinator about one thing (a decision, issue, worker, pull request or artifact) or nothing in particular. It never enters or interrupts the coordinator's own conversation. It reads and suggests; anything it wants done is a suggestion you press. Start one with **Discuss** on the object, `/side` in the coordinator's box, the **dock**, a **Quick ask**, or New side chat in the **Chats** panel tab. Its tab opens beside the coordinator.
  _Avoid_: thread, fork, DM, sidebar, branch.
- **Quick ask**: ⌘⇧K on any screen: a question about what you are looking at, answered in a side chat over the screen. **Open in Chats** moves it beside the coordinator; it stays in the Chats tab either way.
  _Avoid_: spotlight, ask AI, popup chat.
- **Brief**: what a side chat hands the coordinator: an Ask, the facts behind it (Because), what is still open, and its sources, never the transcript. You edit it before it goes. **Do this** waits for the coordinator's next turn; **For context** goes to its inbox; **Remember** proposes a memory; **Needs a decision** opens a decision. **Send update** sends only what changed. What the coordinator does about it shows on the brief's **trail**. `@` in the coordinator's box attaches a side chat's latest brief to your own message; one that has none, or has answered since, drafts one for you to check first.
  _Avoid_: summary, handoff (that is a coordinator's), digest.
- **Catch up**: ask the coordinator what happened since your last message, then go through open decisions one at a time. A button on Since you looked, or `/catchup`.
  _Avoid_: recap, digest (as the button), ahoy (outside the nautical persona).
- **Status report**: ask the coordinator for what needs you, what landed, what is underway and what is next. A button on Overview, or `/status`.
  _Avoid_: bearings, brief, standup.
- **Wrap up**: ask the coordinator to save what its conversation learned to memory and file unfinished work as issues. The coordinator's header, `/wrapup`, and on its own before its conversation is compacted.
  _Avoid_: stow, save, checkpoint.
- **Context**: what the coordinator's conversation holds right now, in tokens, against its model's window. The meter in the coordinator's header.
  _Avoid_: memory (that is the project's), tokens used (that is spend), session.
- **Stop**: interrupt what the coordinator is doing, from its header. It stays running and reads your next message; whatever woke it is not sent again.
- **Compact**: replace the coordinator's conversation with a summary, so each turn reads less. Quark compacts when the context reaches the project's threshold, after a wrap up; Compact now in the context popover skips the wrap up. Set in Settings › Compaction.
  _Avoid_: clear, reset, summarize (as the action), truncate.
- **Change agent**: give the coordinator another harness, model, effort or pool. On the same harness it keeps its conversation; on another it writes a **handoff** for the new coordinator first. Settings › Agent.
  _Avoid_: swap, migrate, restart, switch (as the button).
- **Handoff**: what an old coordinator leaves its successor when the harness changes: its brief, plus the open decisions and unfinished work.
  _Avoid_: summary, transfer, checkpoint.

## State words

- **Busy**: an agent is working right now. Shown as a blue dot with a halo.
  _Avoid_: active, running (in the left list), in progress.
- **Needs you**: something waits on your answer, review or fix. Shown as a violet dot or count. One shortcut, Next attention (⌘J), walks them oldest first.
  _Avoid_: attention required, action needed, alert, notification.
- **Ready**: a worker finished and its PR is green. Green dot.
  _Avoid_: done (until merged), complete.
- **Failed**: a worker or check stopped with an error and nobody is fixing it. Red dot.
  _Avoid_: errored, broken, crashed.
- **Cancelled**: a worker someone stopped on purpose. Its working copy is kept, its open questions are withdrawn, and it never shows under Needs you; Relaunch picks it up again. Grey dot, like idle.
  _Avoid_: failed, killed, aborted.
- **Parked**: a worker that is not running and is waiting on something else. Dimmed row.
  _Avoid_: paused (in the left list), archived, sleeping.

## Copy rules

- Lead with the outcome and its consequence: "Merged. The worker's copy was cleaned up." not "Merge operation succeeded".
- One title per dialog; each element has one job; buttons say what they do ("Switch now", not "OK").
- Never put implementation in copy: no status-file names, event types, endpoint paths or engine terms outside developer tools.
- Never show an issue by its id alone: show its title beside the id (`gluon-e1c Detect secrets integration`), or only the title. Render agent and daemon text with `BeadText` or `BeadMarkdown`, which add the titles.
- Times are relative ("4 min ago") with the exact time on hover.
- A panel whose endpoint is missing says what is unavailable, never an error trace.
