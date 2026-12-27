// PR center helpers: labels, colors and ordering for pull requests, checks and reviews.
import type { Check, ChecksState, PullRequest, PullRequestState, Review, ReviewDecision, ReviewRound } from "./api";

export const PR_STATES: { id: PullRequestState; label: string }[] = [
  { id: "open", label: "Open" },
  { id: "draft", label: "Draft" },
  { id: "merged", label: "Merged" },
  { id: "closed", label: "Closed" },
];

export const prStateMeta: Record<PullRequestState, { label: string; cls: string }> = {
  open: { label: "Open", cls: "green" },
  draft: { label: "Draft", cls: "" },
  merged: { label: "Merged", cls: "accent" },
  closed: { label: "Closed", cls: "red" },
};

export const checksMeta: Record<ChecksState, { label: string; cls: string; glyph: string }> = {
  passing: { label: "Checks passing", cls: "green", glyph: "✓" },
  failing: { label: "Checks failing", cls: "red", glyph: "✗" },
  pending: { label: "Checks running", cls: "yellow", glyph: "●" },
  cancelled: { label: "A check was cancelled", cls: "", glyph: "⊘" },
  none: { label: "No checks", cls: "", glyph: "–" },
};

export const reviewMeta: Record<ReviewDecision, { label: string; cls: string }> = {
  approved: { label: "Approved", cls: "green" },
  changes_requested: { label: "Changes requested", cls: "red" },
  review_required: { label: "Review required", cls: "yellow" },
  none: { label: "No review", cls: "" },
};

/** One check's outcome as shown in the checks list; the forge's own conclusion wins when it says more. */
export function checkOutcome(c: Check): { label: string; cls: string; glyph: string } {
  const said = c.conclusion ? c.conclusion.replace(/_/g, " ") : null;
  switch (c.status) {
    case "pending": return { label: said ?? (c.started_at ? "running" : "queued"), cls: "yellow", glyph: "●" };
    case "success": return { label: said ?? "passed", cls: "green", glyph: "✓" };
    case "neutral": return { label: said ?? "neutral", cls: "", glyph: "–" };
    case "cancelled": return { label: said ?? "cancelled", cls: "", glyph: "⊘" };
    default: return { label: said ?? "failed", cls: "red", glyph: "✗" };
  }
}

export const reviewLabel: Record<Review["state"], { label: string; cls: string }> = {
  approved: { label: "approved", cls: "green" },
  changes_requested: { label: "requested changes", cls: "red" },
  commented: { label: "commented", cls: "" },
  dismissed: { label: "dismissed", cls: "" },
  pending: { label: "is reviewing", cls: "" },
};

/** Failing checks first, then running, then the rest; by name within each group. */
export function sortChecks(checks: Check[]): Check[] {
  const rank = (c: Check) => {
    const o = checkOutcome(c).cls;
    return o === "red" ? 0 : o === "yellow" ? 1 : 2;
  };
  return [...checks].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

/** PRs in one state, optionally one Project, most recently updated first. */
export function filterPrs(prs: PullRequest[], state: PullRequestState, projectId: string | null): PullRequest[] {
  return prs
    .filter((p) => p.state === state && (!projectId || p.project_id === projectId))
    .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? "") || b.number - a.number);
}

export function countByState(prs: PullRequest[], projectId: string | null): Record<PullRequestState, number> {
  const out: Record<PullRequestState, number> = { open: 0, draft: 0, merged: 0, closed: 0 };
  for (const p of prs) if (!projectId || p.project_id === projectId) out[p.state]++;
  return out;
}

/**
 * Why Merge is not a plain click, or null when the PR is ready. `hard` blockers are ones the
 * daemon's guarded merge refuses (not open, conflicting, not green); a soft one needs a second click.
 */
export function mergeBlocker(pr: PullRequest, below?: PullRequest | null, closedBelow?: PullRequest | null): { reason: string; hard: boolean } | null {
  const round = pr.rounds?.[pr.rounds.length - 1];
  // Quark marks a draft of its review loop ready when a person merges it anyway.
  if (pr.state === "draft" && !round) return { reason: "This PR is a draft.", hard: true };
  if (pr.state !== "open" && pr.state !== "draft") return { reason: `This PR is ${pr.state}.`, hard: true };
  if (below) return { reason: `Stacked on #${below.number}: merge that one first.`, hard: true };
  if (closedBelow) return {
    reason: `Stacked on #${closedBelow.number}, which was closed without merging: rebase this onto the default branch, retarget it, or close it.`,
    hard: true,
  };
  if (pr.mergeable === "conflicting") return { reason: "This PR has merge conflicts.", hard: true };
  if (pr.checks_state === "failing") return { reason: "Checks are failing.", hard: true };
  if (pr.checks_state === "pending") return { reason: "Checks are still running.", hard: true };
  if (pr.checks_state === "cancelled") return { reason: "A check was cancelled before it finished: it says nothing about the change, and it can be run again.", hard: true };
  if (pr.review_decision === "changes_requested") return { reason: "A reviewer requested changes.", hard: false };
  if (round && !((round.state === "passed" || round.accepted_by) && round.head_sha === pr.head_sha)) return { reason: roundReason(round, pr), hard: false };
  if (pr.state === "draft") return { reason: "This PR is still a draft.", hard: false };
  return null;
}

/**
 * The automatic-merge wait to show for a pull request, or null when
 * nothing waits. The daemon's text already says what waits and what
 * the person can do, so an unknown kind still shows it; the `since`
 * is appended here, in relative words.
 */
export function mergeWaitText(pr: PullRequest): string | null {
  const w = pr.merge_wait;
  if (!w || pr.state !== "open") return null;
  return w.text;
}

/** When the wait began, relative: "Waiting for 12 min", "Waiting for 3 hr", "Waiting for 2 days". A refusal is not a wait, so it reads as an age: "5 min ago". The exact time goes on hover (see mergeWaitExactSince). */
export function mergeWaitSinceLabel(pr: PullRequest): string | null {
  const since = pr.merge_wait?.since;
  if (!since) return null;
  const t = Date.parse(since);
  if (!Number.isFinite(t)) return null;
  const mins = Math.max(0, Math.round((Date.now() - t) / 60000));
  const age = mins < 60
    ? `${mins} min`
    : Math.floor(mins / 60) < 24
      ? `${Math.floor(mins / 60)} hr`
      : `${Math.floor(mins / 1440)} day${Math.floor(mins / 1440) === 1 ? "" : "s"}`;
  return pr.merge_wait?.kind === "refused" ? `${age} ago` : `Waiting for ${age}`;
}

/** The exact start time of the wait, for hover: always a clock time with the date. */
export function mergeWaitExactSince(pr: PullRequest): string | null {
  const since = pr.merge_wait?.since;
  if (!since) return null;
  const t = Date.parse(since);
  if (!Number.isFinite(t)) return null;
  const d = new Date(t);
  const clock = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return `Since ${clock}, ${d.getDate()} ${d.toLocaleString("en-GB", { month: "short" })} ${d.getFullYear()}`;
}

function roundReason(r: ReviewRound, pr: PullRequest): string {
  if (r.head_sha !== pr.head_sha) return "The review loop has not judged the latest push.";
  if (r.state === "running") return `Round ${r.number} of the review loop is running.`;
  return r.state === "failed" ? `Round ${r.number} of the review loop failed.` : `Round ${r.number} of the review loop could not run.`;
}

/**
 * The open PR that `pr` is stacked on: one in the same repo whose head branch is `pr`'s base.
 * A stack merges from the bottom up; once the one below merges, this one moves onto the default branch.
 */
export function stackedOn(pr: PullRequest, all: Iterable<PullRequest>): PullRequest | null {
  if (!pr.base_ref) return null;
  for (const p of all) {
    if (p.id !== pr.id && p.project_id === pr.project_id && p.repo === pr.repo && p.head_ref === pr.base_ref
      && (p.state === "open" || p.state === "draft")) return p;
  }
  return null;
}

/**
 * The PR below `pr` that was closed without merging, when none of its base branch's PRs merged or is still open:
 * the base was abandoned, and Quark leaves rebasing, retargeting or closing `pr` to a person or the coordinator.
 */
export function closedBelow(pr: PullRequest, all: Iterable<PullRequest>): PullRequest | null {
  if (!pr.base_ref) return null;
  let closed: PullRequest | null = null;
  for (const p of all) {
    if (p.id === pr.id || p.project_id !== pr.project_id || p.repo !== pr.repo || p.head_ref !== pr.base_ref) continue;
    if (p.state !== "closed") return null;
    closed ??= p;
  }
  return closed;
}

/** A task's PRs bottom of the stack first: each after the one whose head branch it is based on, otherwise oldest first. */
export function stackOrder(prs: PullRequest[]): PullRequest[] {
  const byHead = new Map(prs.filter((p) => p.head_ref).map((p) => [p.head_ref as string, p]));
  const depth = (p: PullRequest, seen = new Set<string>()): number => {
    const below = p.base_ref ? byHead.get(p.base_ref) : undefined;
    if (!below || seen.has(below.id)) return 0;
    seen.add(p.id);
    return 1 + depth(below, seen);
  };
  const opened = (p: PullRequest) => p.opened_at ?? "";
  return [...prs].sort((a, b) => depth(a) - depth(b) || opened(a).localeCompare(opened(b)) || a.number - b.number);
}

/** The PR's title, or its number until the forge has been read. */
export const prTitle = (pr: PullRequest) => pr.title ?? `${pr.repo}#${pr.number}`;

// ---- verification evidence (ADR-15) ----

export const GATE_LABEL: Record<string, string> = { checks: "Repository checks", journeys: "Playwright journeys", holdout: "Holdout tests", review: "Review", verify: "Use of the app" };

/** Colors an evidence state (run, gate or case); unknown states read as in progress. */
export function evidenceOutcome(state: string): { cls: string; glyph: string; label: string } {
  const s = state.toLowerCase();
  if (["passed", "pass", "success", "succeeded", "ok"].includes(s)) return { cls: "green", glyph: "✓", label: "passed" };
  if (["failed", "fail", "failure", "error", "errored", "timed_out", "cancelled"].includes(s)) return { cls: "red", glyph: "✗", label: s.replace(/_/g, " ") };
  if (["skipped", "neutral", "not_run"].includes(s)) return { cls: "", glyph: "–", label: s.replace(/_/g, " ") };
  return { cls: "yellow", glyph: "●", label: s.replace(/_/g, " ") };
}

export function caseCounts(cases: { state: string }[]): { passed: number; failed: number; other: number } {
  const out = { passed: 0, failed: 0, other: 0 };
  for (const c of cases) {
    const o = evidenceOutcome(c.state).cls;
    if (o === "green") out.passed++; else if (o === "red") out.failed++; else out.other++;
  }
  return out;
}

/** Failing cases first, then running, then the rest, keeping the engine's order within each. */
export function sortCases<T extends { state: string }>(cases: T[]): T[] {
  const rank = (c: T) => ({ red: 0, yellow: 1 } as Record<string, number>)[evidenceOutcome(c.state).cls] ?? 2;
  return cases.map((c, i) => [c, i] as const).sort((a, b) => rank(a[0]) - rank(b[0]) || a[1] - b[1]).map(([c]) => c);
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function formatMs(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)} s`;
  return `${Math.floor(ms / 60_000)}m ${Math.round((ms % 60_000) / 1000)}s`;
}

/** Playwright's hosted trace viewer loads a trace.zip by URL, in the browser. */
export const traceViewerUrl = (traceUrl: string) => `https://trace.playwright.dev/?trace=${encodeURIComponent(traceUrl)}`;

/** What to say above a list when GitHub couldn't be read for some of it: how many PRs may show an old state, and the
 *  reason most of them share. A PR that GitHub says doesn't exist was read. */
export function outOfDate(prs: PullRequest[]): { title: string; reason: string } | null {
  const reasons = new Map<string, number>();
  for (const pr of prs) if (pr.sync_error && !pr.missing) reasons.set(pr.sync_error, (reasons.get(pr.sync_error) ?? 0) + 1);
  const n = [...reasons.values()].reduce((a, b) => a + b, 0);
  if (!n) return null;
  const [reason] = [...reasons].sort((a, b) => b[1] - a[1])[0];
  return { title: n === 1 ? "1 PR may be out of date." : `${n} PRs may be out of date.`, reason: `Quark couldn't read GitHub: ${reason}` };
}
