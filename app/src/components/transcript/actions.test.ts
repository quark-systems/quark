import { describe, expect, it } from "vitest";
import type { ToolInfo, TranscriptItem } from "../../api";
import { actionTitle, coordinatorAction } from "./actions";
import type { Step, StepStatus } from "./turns";

const shell = (command: string, status: StepStatus = "ok", tool: Partial<ToolInfo> | null = {}): Step => {
  const call: TranscriptItem = {
    id: 1, role: "tool_call", text: JSON.stringify({ command }), tool_name: "Bash", is_error: false, truncated: false,
    tool: tool ? { kind: "shell", title: `Run ${command}`, command, ...tool } : undefined,
  };
  return { key: 1, call, status };
};

describe("coordinatorAction", () => {
  it("recognizes workers, scouts and second mates being started", () => {
    expect(coordinatorAction(shell("bin/fm-spawn.sh event-stream projects/quark --mode no-mistakes --yolo off")))
      .toEqual({ kind: "spawn", task: "event-stream", role: "worker", relaunch: false });
    expect(coordinatorAction(shell('cd "$FM_HOME" && ./bin/fm-spawn.sh ui-audit projects/quark --scout')))
      .toMatchObject({ task: "ui-audit", role: "scout" });
    expect(coordinatorAction(shell("/opt/fm/bin/fm-spawn.sh web-home --secondmate"))).toMatchObject({ role: "second mate" });
    const relaunch = coordinatorAction(shell("bin/fm-spawn.sh event-stream --relaunch"))!;
    expect(relaunch).toMatchObject({ relaunch: true });
    expect(actionTitle(relaunch)).toBe("Relaunched worker");
  });

  it("recognizes a question held for the person, with its reason", () => {
    expect(coordinatorAction(shell('bin/fm-captain-hold.sh hold decision-records --reason "Keep ADRs in docs/ or a wiki?"')))
      .toEqual({ kind: "decision", task: "decision-records", reason: "Keep ADRs in docs/ or a wiki?" });
    expect(coordinatorAction(shell("bin/fm-captain-hold.sh hold x --reason='quoted'"))).toMatchObject({ reason: "quoted" });
    expect(coordinatorAction(shell("bin/fm-captain-hold.sh hold x"))).toEqual({ kind: "decision", task: "x", reason: undefined });
    expect(actionTitle({ kind: "decision", task: "x" })).toBe("Asked you to decide");
  });

  it("reads the command from the raw input when the daemon recorded no summary", () => {
    expect(coordinatorAction(shell("bin/fm-spawn.sh a dir", "ok", null))).toMatchObject({ kind: "spawn", task: "a" });
  });

  it("ignores failed calls, other tools and lookalikes", () => {
    expect(coordinatorAction(shell("bin/fm-spawn.sh a dir", "error"))).toBeNull();
    expect(coordinatorAction(shell("sed -n 1,40p bin/fm-spawn.sh"))).toBeNull();
    expect(coordinatorAction(shell("bin/fm-captain-hold.sh release x"))).toBeNull();
    expect(coordinatorAction(shell("bin/fm-spawn.sh a", "ok", { kind: "read" }))).toBeNull();
  });

  it("reads the native coordinator's ask_user calls as decisions, with the number it was filed under", () => {
    const ask = (input: unknown, result?: string, status: StepStatus = "ok"): Step => ({
      key: 2, status,
      call: { id: 2, role: "tool_call", text: JSON.stringify(input), tool_name: "mcp__quark-coordinator__ask_user", is_error: false, truncated: false, tool: { kind: "other", title: "quark-coordinator: ask_user" } },
      result: result === undefined ? undefined : { id: 3, role: "tool_result", text: result, is_error: false, truncated: false },
    });
    const input = { key: "cache", question: "Redis or memory?", context: "Sessions need a store.", options: ["Redis", { label: "Memory", consequence: "Lost on restart" }], recommended: "Redis" };
    expect(coordinatorAction(ask(input, "Asked the user (decision 12). Their answer wakes you; keep the rest of the work moving."))).toEqual({
      kind: "ask", key: "cache", question: "Redis or memory?", context: "Sessions need a store.",
      options: [{ label: "Redis" }, { label: "Memory", consequence: "Lost on restart" }], recommended: "Redis", number: 12,
    });
    expect(coordinatorAction(ask(input))).toMatchObject({ kind: "ask", number: undefined });
    expect(actionTitle(coordinatorAction(ask(input))!)).toBe("Asked you to decide");
    expect(coordinatorAction(ask(input, "refused", "error"))).toBeNull();
    expect(coordinatorAction(ask({ key: "k" }))).toBeNull();
  });

  it("reads ask_user calls a Kiro coordinator recorded as its generic tool_call", () => {
    const input = { key: "route", question: "Which route?", options: ["L1", "L2"], recommended: "L1" };
    const kiro = (tool_id: string): Step => ({
      key: 4, status: "ok",
      call: { id: 4, role: "tool_call", text: JSON.stringify({ arguments: input, tool_id }), tool_name: "tool_call", is_error: false, truncated: false, tool: { kind: "other", title: "tool_call" } },
      result: { id: 5, role: "tool_result", text: "Asked the user (decision 126). Their answer wakes you.", is_error: false, truncated: false },
    });
    for (const id of ["tool::quark-coordinator::ask_user", "quark-coordinator::ask_user"]) {
      expect(coordinatorAction(kiro(id))).toEqual({
        kind: "ask", key: "route", question: "Which route?", context: undefined,
        options: [{ label: "L1" }, { label: "L2" }],
        recommended: "L1", number: 126,
      });
    }
    expect(coordinatorAction(kiro("tool::quark-coordinator::fleet"))).toBeNull();
    expect(coordinatorAction(kiro("ask_user"))).toBeNull();
  });
  it("reads propose_split results as a plan to review", () => {
    const a = coordinatorAction({
      key: 6, status: "ok",
      call: { id: 6, role: "tool_call", text: "{}", tool_name: "mcp__quark-coordinator__propose_split", is_error: false, truncated: false, tool: { kind: "other", title: "propose_split" } },
      result: { id: 7, role: "tool_result", text: "Split plan, revision 1 (last changed by coordinator). Each team takes:\n- Engine: 3 issues (2 open), 1 memories, 0 library files\n", is_error: false, truncated: false },
    });
    expect(a).toEqual({ kind: "split", teams: ["Engine"], issues: 3, memories: 1, files: 0, blocked: 0 });
  });
  it("reads publish_artifact results as library cards", () => {
    const pub = (result: string, status: StepStatus = "ok"): Step => ({
      key: 4, status,
      call: { id: 4, role: "tool_call", text: "{}", tool_name: "mcp__quark-coordinator__publish_artifact", is_error: false, truncated: false, tool: { kind: "other", title: "publish_artifact" } },
      result: { id: 5, role: "tool_result", text: result, is_error: false, truncated: false },
    });
    const a = coordinatorAction(pub('Published doc "Release plan" as release-plan version 2 (art_01abc, library/release-plan/plan.md).'));
    expect(a).toEqual({ kind: "artifact", slug: "release-plan", title: "Release plan", version: 2 });
    expect(actionTitle(a!)).toBe("Published version 2");
    expect(actionTitle({ kind: "artifact", slug: "x", title: "x", version: 1 })).toBe("Added to the library");
    expect(coordinatorAction(pub("invalid artifact: no path"))).toBeNull();
    expect(coordinatorAction(pub('Published doc "x" as x version 1 (art_1, library/x/x.md).', "error"))).toBeNull();
  });
});
