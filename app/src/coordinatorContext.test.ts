import { describe, expect, it } from "vitest";
import type { CoordinatorContext, CoordinatorSwitch } from "./api";
import { agentLine, agentParts, compactingNow, modelNote, compactionLine, contextLine, fullness, nextSwitchSeen, switching, switchLine, tokens, type SwitchSeen } from "./coordinatorContext";

const ctx = (c: Partial<CoordinatorContext> = {}): CoordinatorContext => ({
  coordinator_id: "p",
  agent_config: { harness: "claude-code", model: "opus", effort: "high", pool: null },
  context_tokens: 46_000, window_tokens: 200_000,
  compaction: { auto: true, at_percent: 70 }, compact_at_tokens: 140_000, compacting: "idle",
  ...c,
});

const sw = (id: string, state: CoordinatorSwitch["state"]): CoordinatorSwitch => ({
  id, project_id: "p", from: null, to: { harness: "claude-code", model: "opus", effort: null, pool: null },
  kind: "resume", state, requested_at: "t", updated_at: "t",
});

describe("nextSwitchSeen (when onChanged fires)", () => {
  const feed = (answers: (CoordinatorSwitch | null | undefined)[], pid = "p") =>
    answers.reduce<{ seen: SwitchSeen | null; counts: boolean[] }>(
      (acc, next) => { const r = nextSwitchSeen(acc.seen, pid, next); return { seen: r.seen, counts: [...acc.counts, r.counts] }; },
      { seen: null, counts: [] });
  it("no switch, then switching, counts", () => {
    expect(feed([null, sw("sw1", "switching")]).counts).toEqual([false, true]);
  });
  it("done(a) to starting(b) counts", () => {
    expect(feed([sw("a", "done"), sw("b", "starting")]).counts).toEqual([false, true]);
  });
  it("done(a) to done(b) counts: the id counts too", () => {
    expect(feed([sw("a", "done"), sw("b", "done")]).counts).toEqual([false, true]);
  });
  it("the same answer twice counts nothing", () => {
    expect(feed([sw("a", "done"), sw("a", "done")]).counts).toEqual([false, false]);
    expect(feed([null, null]).counts).toEqual([false, false]);
  });
  it("a first answer of done counts nothing", () => {
    expect(feed([sw("a", "done")]).counts).toEqual([false]);
  });
  it("requested counts nothing", () => {
    expect(feed([null, sw("a", "requested")]).counts).toEqual([false, false]);
    expect(feed([sw("a", "requested"), sw("a", "requested")]).counts).toEqual([false, false]);
  });
  it("a new pid starts a new baseline", () => {
    const first = nextSwitchSeen(null, "p1", sw("a", "done"));
    const other = nextSwitchSeen(first.seen, "p2", sw("a", "done"));
    expect(other.counts).toBe(false);
    expect(other.seen.pid).toBe("p2");
  });
  it("every later state of one switch counts", () => {
    expect(feed([sw("a", "requested"), sw("a", "switching"), sw("a", "starting"), sw("a", "done")]).counts)
      .toEqual([false, true, true, true]);
  });
});

describe("coordinator context", () => {
  it("writes token counts short", () => {
    expect(tokens(800)).toBe("800");
    expect(tokens(46_400)).toBe("46k");
    expect(tokens(1_000_000)).toBe("1M");
    expect(tokens(1_250_000)).toBe("1.3M");
  });
  it("names the agent, falling back to what the harness picks", () => {
    expect(agentLine(ctx())).toEqual({ harness: "Claude Code", model: "opus", effort: "high effort" });
    const a = agentLine(ctx({ agent_config: { harness: "claude-code" }, model_seen: "claude-opus-5-5" }));
    expect(a.model).toBe("claude-opus-5-5");
    expect(a.effort).toBe("default effort");
  });
  it("names the model the session runs when the harness switched away from the chosen one", () => {
    const kiro = ctx({ agent_config: { harness: "kiro", model: "claude-opus-5.5", effort: "medium" }, model_seen: "claude-opus-4.8" });
    expect(agentParts(kiro, " · ")).toBe("Kiro CLI · claude-opus-4.8 · medium effort");
    expect(modelNote(kiro)).toMatch(/^Running claude-opus-4.8, not the chosen claude-opus-5.5/);
    expect(modelNote(ctx({ model_seen: "claude-opus-5-5" }))).toBeNull();
    expect(modelNote(ctx())).toBeNull();
  });
  it("names a harness that picks its own model by what it used, with no effort", () => {
    const bob = ctx({ agent_config: { harness: "bob" }, model_seen: "premium-ide", window_tokens: 270_000 });
    expect(agentLine(bob)).toEqual({ harness: "IBM Bob", model: "premium-ide", effort: null });
    expect(agentParts(bob, " · ")).toBe("IBM Bob · premium-ide");
    expect(agentParts(ctx(), " · ")).toBe("Claude Code · opus · high effort");
    expect(fullness(bob)).toBe("17%");
  });
  it("says how full the context is", () => {
    expect(fullness(ctx())).toBe("23%");
    expect(fullness(ctx({ window_tokens: null }))).toBe("46k");
    expect(fullness(ctx({ context_tokens: null }))).toBe("–");
    expect(contextLine(ctx())).toBe("46k of 200k tokens");
    expect(contextLine(ctx({ context_tokens: null, last_compaction: { text: "x" } }))).toMatch(/since it was compacted/);
  });
  it("says what happens about compaction", () => {
    expect(compactionLine(ctx())).toBe("Compacts when the context is 70% full (140k tokens), after a wrap up.");
    expect(compactionLine(ctx({ compaction: { auto: false, at_percent: 70 }, compact_at_tokens: null }))).toMatch(/^Automatic compaction is off\. Claude Code compacts/);
    expect(compactionLine(ctx({ compacting: "wrapping_up" }))).toBe("Wrapping up, then compacting.");
  });
  it("says how far a change of agent got", () => {
    const sw = (c: Partial<CoordinatorSwitch>): CoordinatorSwitch => ({
      id: "sw_1", project_id: "p", from: { harness: "claude-code", model: "sonnet" }, to: { harness: "claude-code", model: "opus", effort: "high" },
      kind: "resume", state: "requested", requested_at: "t", updated_at: "t", ...c,
    });
    expect(switching(sw({}))).toBe(true);
    expect(switching(sw({ state: "failed" }))).toBe(false);
    expect(switchLine(sw({ state: "wrapping_up", kind: "handoff" }))).toBe("Changing to Claude Code, opus, high effort. The coordinator is saving its work and writing a handoff.");
    expect(switchLine(sw({ state: "done" }))).toBe("Changed from Claude Code, sonnet, default effort to Claude Code, opus, high effort, in the same conversation.");
    expect(switchLine(sw({ state: "failed", error: "no account" }))).toBe("Could not change to Claude Code, opus, high effort: no account. The coordinator kept Claude Code, sonnet, default effort.");
    expect(switchLine(sw({ state: "done", kind: "handoff", to: { harness: "bob" } }))).toBe("Changed from Claude Code, sonnet, default effort to IBM Bob, with a handoff.");
    const bob = { harness: "bob" };
    expect(switchLine(sw({ state: "starting", from: bob, to: bob }))).toBe("Restarting IBM Bob.");
    expect(switchLine(sw({ state: "done", from: bob, to: bob }))).toBe("Restarted IBM Bob, in the same conversation.");
  });
  it("says when a compaction is under way, and since when", () => {
    expect(compactingNow(ctx())).toBeNull();
    expect(compactingNow(null)).toBeNull();
    expect(compactingNow(ctx({ compacting: "compacting", compacting_since: "2026-12-06T20:00:10Z" })))
      .toEqual({ phase: "compacting", since: Date.parse("2026-12-06T20:00:10Z") });
    expect(compactingNow(ctx({ compacting: "wrapping_up" }))).toEqual({ phase: "wrapping_up", since: undefined });
  });
});
