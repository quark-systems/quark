# ActivityLog

A project's whole run as one timeline: what people said, the coordinator's replies and orchestration, workers starting, reporting and finishing, PRs opened, updated and merged, decisions, memories, issues and artifacts, oldest first on a rail of dots.

- **Rail.** Lane 0 is the coordinator and the people. Each worker gets its own lane, forking off where it was started and merging back where it finished, failed or was stopped. Build the lanes with `railFor(rows)`, where `starts` marks the row that started a worker, `worker` marks a worker's own row and `ends` marks its last one. Pass each row as `rail` and `lanes` to the log. There are up to 3 worker lanes, and more workers at once share the last.
- **Dots.** `running` (busy, pulses), `needs-you` (agent violet, only while the decision or memory is still open), `ok`, `failed`, `person` (solid ink) and `info` (hollow). A failed or running moment also carries a `badge` word, because colour is never the only signal.
- **Needs you in place.** A moment that waits on a person holds its `card`: the inline decision or a memory to keep, discard or file as an issue. It is the same object the coordinator transcript shows, so answering it in either place answers both. The Activity tab also pins open ones above the log ("Needs you · N").
- **Head line.** `who` is the actor's mark and name, `kind` a short mono word (decision, PR, memory), then the badge. `text` is one line, and longer text goes in `detail`, folded behind More.
- **Chips.** Use `ActivityChip` for the PR, worker, issue or file a moment is about. Show issues by title, never by bare id.
- `group` labels a day (Today, Yesterday, then dates). Use `before` for a Show earlier button. The log follows new moments unless the reader has scrolled up.
- Use the glossary's words: person, worker, issue, decision.

In the app this is `ui/ActivityLog.tsx` and `ui/activityRail.ts`, fed by `GET /v1/projects/{id}/activity` in `shell/ActivityFeed.tsx`. QuarkBar's Activity menu shows the same entries from `GET /v1/activity`. Design ideas came from affectUI's agent activity log. No code was taken from it, since it is a paid component.
