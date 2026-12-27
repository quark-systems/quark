import { describe, expect, it } from "vitest";
import type { PullRequest } from "./api";
import { applyEvent, initialState } from "./store";
import { caseCounts, checkOutcome, closedBelow, countByState, evidenceOutcome, filterPrs, formatBytes, formatMs, mergeBlocker, mergeWaitExactSince, mergeWaitSinceLabel, mergeWaitText, outOfDate, sortCases, sortChecks, stackedOn, stackOrder, traceViewerUrl } from "./prs";
import { anchorOf } from "./components/diff/model";

const pr = (over: Partial<PullRequest> = {}): PullRequest => ({
  id: "pr-1", project_id: "p1", provider: "github", repo: "o/r", number: 1, url: "https://github.com/o/r/pull/1", title: "T",
  state: "open", head_ref: "h", base_ref: "main", head_sha: "abc", mergeable: "mergeable", checks_state: "passing",
  review_decision: "none", checks: [], reviews: [],
  opened_at: "2026-10-02T10:00:00Z", updated_at: "2026-10-02T10:00:00Z", ...over,
});
const ev = (seq: number, type: string, payload: unknown) => ({ seq, type, payload, project_id: "p1", ts: "" });

describe("mergeWaitText", () => {
  it("returns the reason text", () => {
    expect(mergeWaitText(pr({ merge_wait: { kind: "unpushed_commits", text: "the worker has commits that are not pushed yet.", since: new Date(Date.now() - 12 * 60000).toISOString() } }))).toBe("the worker has commits that are not pushed yet.");
  });
  it("labels every wait relative, with the exact time for hover", () => {
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "unpushed_commits", text: "x", since: new Date(Date.now() - 12 * 60000).toISOString() } }))).toBe("Waiting for 12 min");
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "unpushed_commits", text: "x", since: new Date(Date.now() - 3600000).toISOString() } }))).toBe("Waiting for 1 hr");
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "unpushed_commits", text: "x", since: new Date(Date.now() - 86400000).toISOString() } }))).toBe("Waiting for 1 day");
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "unpushed_commits", text: "x", since: new Date(Date.now() - 2 * 86400000).toISOString() } }))).toBe("Waiting for 2 days");
    // A refusal is not a wait: an age, not "Waiting for".
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "refused", text: "x", since: new Date(Date.now() - 5 * 60000).toISOString() } }))).toBe("5 min ago");
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "refused", text: "x", since: new Date(Date.now() - 86400000).toISOString() } }))).toBe("1 day ago");
    expect(mergeWaitSinceLabel(pr({ merge_wait: { kind: "refused", text: "x", since: new Date(Date.now() - 2 * 86400000).toISOString() } }))).toBe("2 days ago");
    expect(mergeWaitExactSince(pr({ merge_wait: { kind: "refused", text: "x", since: new Date(Date.now() - 2 * 86400000).toISOString() } }))).toMatch(/^Since \d\d:\d\d, \d+ [A-Z][a-z]+ \d{4}$/);
  });
  it("shows the text for an unknown kind", () => {
    expect(mergeWaitText(pr({ merge_wait: { kind: "some_new_kind", text: "Automatic merging is waiting: something new." } }))).toBe("Automatic merging is waiting: something new.");
  });
  it("shows nothing without a wait or when not open", () => {
    expect(mergeWaitText(pr())).toBeNull();
    expect(mergeWaitText(pr({ state: "merged", merge_wait: { kind: "refused", text: "x" } }))).toBeNull();
  });
});

describe("PR events", () => {
  it("upserts a full PR from pr.updated and counts activity", () => {
    let s = applyEvent(initialState, ev(1, "pr.updated", pr()));
    s = applyEvent(s, ev(2, "pr.updated", pr({ state: "merged" })));
    expect(s.pullRequests["pr-1"].state).toBe("merged");
    expect(s.prActivity["pr-1"]).toBe(2);
  });
  it("counts activity for checks and reviews of PRs not loaded", () => {
    const s = applyEvent(initialState, ev(1, "check.updated", { pull_request_id: "pr-9", check: { name: "ci", status: "success" } }));
    expect(s.pullRequests).toEqual({});
    expect(s.prActivity["pr-9"]).toBe(1);
  });
  it("merges a check or review into a loaded PR, skipping checks for an older head", () => {
    let s = applyEvent(initialState, ev(1, "pr.updated", pr({ checks: [{ name: "ci", status: "pending" }] })));
    s = applyEvent(s, ev(2, "check.updated", { pull_request_id: "pr-1", head_sha: "abc", check: { name: "ci", status: "success" } }));
    s = applyEvent(s, ev(3, "check.updated", { pull_request_id: "pr-1", head_sha: "old", check: { name: "ci", status: "failure" } }));
    s = applyEvent(s, ev(4, "review.updated", { pull_request_id: "pr-1", review: { id: "r1", state: "approved", body: "" } }));
    expect(s.pullRequests["pr-1"].checks).toEqual([{ name: "ci", status: "success" }]);
    expect(s.pullRequests["pr-1"].reviews.map((r) => r.id)).toEqual(["r1"]);
    expect(s.prActivity["pr-1"]).toBe(4);
  });
  it("drops a removed PR", () => {
    let s = applyEvent(initialState, ev(1, "pr.updated", pr()));
    s = applyEvent(s, ev(2, "pr.removed", { pull_request_id: "pr-1", url: pr().url }));
    expect(s.pullRequests).toEqual({});
  });
  it("ignores events without a PR id", () => {
    expect(applyEvent(initialState, ev(1, "review.updated", {}))).toBe(initialState);
  });
});

describe("PR helpers", () => {
  const list = [
    pr({ id: "a", updated_at: "2026-10-02T10:00:00Z" }), pr({ id: "b", updated_at: "2026-10-02T11:00:00Z" }),
    pr({ id: "c", state: "merged" }), pr({ id: "d", project_id: "p2" }),
  ];
  it("filters by state and Project, newest first", () => {
    expect(filterPrs(list, "open", null).map((p) => p.id)).toEqual(["b", "a", "d"]);
    expect(filterPrs(list, "open", "p2").map((p) => p.id)).toEqual(["d"]);
    expect(countByState(list, "p1")).toEqual({ open: 2, draft: 0, merged: 1, closed: 0 });
  });
  it("names what blocks a merge", () => {
    expect(mergeBlocker(pr())).toBeNull();
    expect(mergeBlocker(pr({ checks_state: "failing" }))).toEqual({ reason: "Checks are failing.", hard: true });
    const cancelled = mergeBlocker(pr({ checks_state: "cancelled" }));
    expect(cancelled?.hard).toBe(true);
    expect(cancelled?.reason).toMatch(/cancelled before it finished/);
    expect(cancelled?.reason).not.toMatch(/failing/i);
    expect(checkOutcome({ name: "ci", status: "cancelled", conclusion: "cancelled" })).toEqual({ label: "cancelled", cls: "", glyph: "⊘" });
    expect(mergeBlocker(pr({ mergeable: "conflicting" }))?.reason).toMatch(/conflicts/);
    expect(mergeBlocker(pr({ state: "draft" }))?.hard).toBe(true);
    expect(mergeBlocker(pr({ review_decision: "changes_requested" }))?.hard).toBe(false);
  });
  it("asks twice to merge past the review loop, and lets a passed round through", () => {
    const round = (state: "passed" | "failed" | "running", head_sha = "abc") =>
      ({ id: "r", number: 2, head_sha, carried: false, state, stages: [], started_at: "2026-10-02T10:00:00Z" });
    expect(mergeBlocker(pr({ state: "draft", rounds: [round("failed")] }))).toEqual({ reason: "Round 2 of the review loop failed.", hard: false });
    expect(mergeBlocker(pr({ rounds: [round("passed")] }))).toBeNull();
    expect(mergeBlocker(pr({ rounds: [{ ...round("failed"), accepted_by: "matt" }] }))).toBeNull();
    expect(mergeBlocker(pr({ rounds: [round("passed", "old")] }))?.reason).toMatch(/latest push/);
  });
  it("finds the PR a stacked one sits on and orders a stack bottom first", () => {
    const bottom = pr({ id: "b20", number: 20, head_ref: "feat-a", base_ref: "main", opened_at: "2026-10-02T11:00:00Z" });
    const top = pr({ id: "b21", number: 21, head_ref: "feat-b", base_ref: "feat-a", opened_at: "2026-10-02T10:00:00Z" });
    expect(stackedOn(top, [bottom, top])?.id).toBe("b20");
    expect(stackedOn(bottom, [bottom, top])).toBeNull();
    expect(stackedOn(top, [{ ...bottom, state: "merged" }, top])).toBeNull();
    expect(mergeBlocker(top, bottom)).toEqual({ reason: "Stacked on #20: merge that one first.", hard: true });
    // The PR below closed unmerged: flagged, not retargeted.
    const closed = { ...bottom, state: "closed" as const };
    expect(closedBelow(top, [closed, top])?.id).toBe("b20");
    expect(closedBelow(top, [closed, { ...bottom, id: "b22", state: "open" as const }, top])).toBeNull();
    expect(closedBelow(top, [{ ...bottom, state: "merged" as const }, top])).toBeNull();
    expect(mergeBlocker(top, null, closed)).toEqual({
      reason: "Stacked on #20, which was closed without merging: rebase this onto the default branch, retarget it, or close it.",
      hard: true,
    });
    expect(stackOrder([top, bottom]).map((p) => p.number)).toEqual([20, 21]);
  });
  it("puts failing checks first", () => {
    const checks = sortChecks([
      { name: "a", status: "success" },
      { name: "b", status: "pending" },
      { name: "c", status: "failure", conclusion: "timed_out" },
    ]);
    expect(checks.map((c) => c.name)).toEqual(["c", "b", "a"]);
  });
  it("anchors comments on the new side unless the line was deleted", () => {
    expect(anchorOf({ kind: "add", text: "", new: 5 })).toEqual({ line: 5, side: "new" });
    expect(anchorOf({ kind: "ctx", text: "", old: 3, new: 4 })).toEqual({ line: 4, side: "new" });
    expect(anchorOf({ kind: "del", text: "", old: 7 })).toEqual({ line: 7, side: "old" });
    expect(anchorOf({ kind: "hunk", text: "@@" })).toBeNull();
  });
});

describe("evidence helpers", () => {
  it("colors states, treating unknown ones as in progress", () => {
    expect(evidenceOutcome("passed").cls).toBe("green");
    expect(evidenceOutcome("failed").cls).toBe("red");
    expect(evidenceOutcome("skipped").cls).toBe("");
    expect(evidenceOutcome("running")).toEqual({ cls: "yellow", glyph: "●", label: "running" });
  });
  it("counts and orders cases, failures first", () => {
    const cases = [{ name: "a", state: "passed" }, { name: "b", state: "running" }, { name: "c", state: "failed" }, { name: "d", state: "passed" }];
    expect(caseCounts(cases)).toEqual({ passed: 2, failed: 1, other: 1 });
    expect(sortCases(cases).map((c) => c.name)).toEqual(["c", "b", "a", "d"]);
  });
  it("formats sizes, durations and trace viewer links", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(5 * 1024 * 1024)).toBe("5.0 MB");
    expect(formatMs(450)).toBe("450 ms");
    expect(formatMs(30000)).toBe("30 s");
    expect(formatMs(95000)).toBe("1m 35s");
    expect(traceViewerUrl("http://127.0.0.1:7380/a b.zip")).toBe("https://trace.playwright.dev/?trace=http%3A%2F%2F127.0.0.1%3A7380%2Fa%20b.zip");
  });
});

describe("PRs GitHub couldn't be read for", () => {
  it("says how many may be out of date, and the reason most share", () => {
    const locked = "the system keyring is locked";
    expect(outOfDate([pr(), pr({ sync_error: null })])).toBeNull();
    expect(outOfDate([pr({ sync_error: "o/r#1 does not exist", missing: true })])).toBeNull();
    expect(outOfDate([pr({ sync_error: locked }), pr()])).toEqual({
      title: "1 PR may be out of date.", reason: `Quark couldn't read GitHub: ${locked}`,
    });
    const many = outOfDate([pr({ sync_error: "HTTP 502" }), pr({ sync_error: locked }), pr({ sync_error: locked })]);
    expect(many).toEqual({ title: "3 PRs may be out of date.", reason: `Quark couldn't read GitHub: ${locked}` });
  });
});
