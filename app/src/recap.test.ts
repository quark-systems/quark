import { describe, expect, it } from "vitest";
import type { ActivityEntry, ActivityRef } from "./api";
import { AWAY_AFTER, comeBack } from "./away";
import { recapOf, recapSummary, sparkBars } from "./recap";

const T0 = Date.parse("2026-12-24T00:00:00Z");
const at = (m: number) => new Date(T0 + m * 60_000).toISOString();
let seq = 0;
const e = (m: number, kind: ActivityEntry["kind"], status: ActivityEntry["status"], ref?: ActivityRef, over: Partial<ActivityEntry> = {}): ActivityEntry =>
  ({ seq: ++seq, at: at(m), project_id: "p1", kind, actor: { kind: "quark" }, text: kind, status, refs: ref ? [ref] : [], ...over });
const ref = (kind: ActivityRef["kind"], id: string): ActivityRef => ({ kind, id, label: id });

describe("recapOf", () => {
  it("keeps what still waits, drops failures that recovered, and counts a merged worker once", () => {
    const w = (id: string) => ({ actor: { kind: "worker" as const, task_id: id } });
    const r = recapOf([
      e(1, "decision_opened", "needs_you", ref("decision", "d1")), e(2, "decision_opened", "needs_you", ref("decision", "d2")),
      e(3, "task_failed", "failed", ref("task", "t1"), w("t1")), e(4, "task_started", "running", ref("task", "t1")),
      e(5, "checks_failed", "failed", ref("pull_request", "a")), e(6, "checks_failed", "failed", ref("pull_request", "a")),
      e(7, "task_done", "ok", ref("task", "t2"), w("t2")), e(8, "pr_merged", "ok", undefined, { refs: [ref("pull_request", "b"), ref("task", "t2")] }),
      e(9, "issue_closed", "ok", ref("issue", "i1")), e(10, "issue_closed", "ok", ref("issue", "i2")),
      e(11, "reply", "info"), e(700, "task_done", "ok", ref("task", "late")),
    ], at(0), at(600), (x) => x.id === "d1");
    expect(r.needs.map((i) => i.ref?.id)).toEqual(["d1"]);
    expect(r.failed.map((i) => i.ref?.id)).toEqual(["a"]);
    expect(r.done.map((i) => i.text)).toEqual(["Closed 2 issues", "pr_merged"]);
    expect(recapSummary(r)).toBe("10 events · 1 needs you · 1 failed · 2 done");
  });

  it("lists a worker that is still stuck once, and not one that only asked a question since answered", () => {
    const r = recapOf([
      e(1, "task_blocked", "needs_you", ref("task", "t1")), e(2, "task_blocked", "needs_you", ref("task", "t1")),
      e(3, "task_blocked", "needs_you", ref("task", "t2")),
      e(4, "decision_opened", "needs_you", undefined, { refs: [ref("decision", "answered"), ref("task", "t1")] }),
    ], at(0), at(600), (x) => x.id === "t1");
    expect(r.needs.map((i) => [i.ref?.id, i.stuck])).toEqual([["t1", true]]);
  });

  it("puts each event in its bar and colours it by what matters most", () => {
    const bars = sparkBars([e(0, "pr_opened", "ok"), e(59, "task_failed", "failed"), e(59, "decision_opened", "needs_you"), e(60, "task_done", "ok")], T0, T0 + 3_600_000, 4);
    expect(bars.map((b) => [b.n, b.state])).toEqual([[1, undefined], [0, undefined], [0, undefined], [3, "needs"]]);
    expect(bars[3].label).toContain("3 events, 1 needed you, 1 failed");
  });
});

describe("comeBack", () => {
  const now = T0 + 10 * AWAY_AFTER;
  it("starts at a real gap, and an unread stretch only grows", () => {
    expect(comeBack(null, null, now)).toBeNull();
    expect(comeBack(now - AWAY_AFTER + 1, null, now)).toBeNull();
    expect(comeBack(now - AWAY_AFTER, null, now)).toEqual({ from: new Date(now - AWAY_AFTER).toISOString(), to: new Date(now).toISOString() });
    const unread = { from: at(0), to: at(5) };
    expect(comeBack(now - 1000, unread, now)).toBe(unread);
    expect(comeBack(now - AWAY_AFTER, unread, now)).toEqual({ from: at(0), to: new Date(now).toISOString() });
  });
});
