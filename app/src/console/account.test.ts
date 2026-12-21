import { describe, expect, it } from "vitest";
import { MY_AGENTS, myAgentLine } from "./MyAgents";

const claude = MY_AGENTS.find((a) => a.kind === "claude")!;

describe("a person's agent, in one line", () => {
  it("says what connecting takes", () => {
    expect(myAgentLine(claude, undefined, true)).toBe("Use your own Claude subscription");
    expect(myAgentLine(claude, undefined, false, "Acme Robotics")).toBe("Acme Robotics doesn't allow it");
  });
  it("says when it works from a sign-in kept only in this runtime", () => {
    expect(myAgentLine(claude, undefined, true, undefined, { hint: "…bgAA" })).toBe("Connected in this runtime with a token ending …bgAA · moving to your account");
    expect(myAgentLine(claude, undefined, true, undefined, {})).toBe("Connected in this runtime · moving to your account");
    // A sign-in kept with the account wins.
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, true, undefined, { hint: "…bgAA" })).toBe("Connected with your Claude subscription");
  });
  it("says how it is connected, and only what is known", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, true)).toBe("Connected with your Claude subscription");
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null, projects: 1 }, true)).toBe("Connected with your Claude subscription · used by 1 project");
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, false, "Acme Robotics")).toBe("Connected with your Claude subscription · not allowed in Acme Robotics");
  });
  it("says how much quota is left, as the runtime last read it", () => {
    const at = (remaining_percent: number) => ({ kind: "claude", hint: "", since: null, quota: { state: "known", remaining_percent } });
    expect(myAgentLine(claude, at(41.6), true)).toBe("Connected with your Claude subscription · 42% of quota left");
    expect(myAgentLine(claude, at(0), true)).toBe("Connected with your Claude subscription · out of quota");
    expect(myAgentLine(claude, { ...at(10), quota: { state: "error" } }, true)).toBe("Connected with your Claude subscription");
  });
  it("asks for a reconnect when the vendor stopped accepting it", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null, state: "broken" }, true)).toBe("Anthropic stopped accepting your Claude subscription. Connect it again.");
  });
  it("names Codex's ChatGPT plan and the account it signs in as", () => {
    const codex = MY_AGENTS.find((a) => a.kind === "codex")!;
    expect(myAgentLine(codex, { kind: "codex", hint: "jane@example.com", since: null, method: "subscription", plan: "pro" }, true))
      .toBe("Connected with your ChatGPT Pro plan · as jane@example.com");
    expect(myAgentLine(codex, { kind: "codex", hint: "wxyz", since: null, method: "api_key" }, true)).toBe("Connected with your OpenAI API key");
  });
  it("names Kiro's Builder ID", () => {
    const kiro = MY_AGENTS.find((a) => a.kind === "kiro")!;
    expect(myAgentLine(kiro, { kind: "kiro", hint: "Builder ID", since: null, method: "subscription" }, true)).toBe("Connected with your AWS Builder ID");
    expect(myAgentLine(kiro, { kind: "kiro", hint: "wxyz", since: null, method: "api_key" }, true)).toBe("Connected with your Kiro API key");
  });
  it("names Claude's Anthropic API key", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "wxyz", since: null, method: "api_key" }, true)).toBe("Connected with your Anthropic API key");
    expect(myAgentLine(claude, { kind: "claude", hint: "wxyz", since: null, method: "subscription" }, true)).toBe("Connected with your Claude subscription");
  });
  it("never shows any part of the stored secret", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "x9Qd", since: null }, true)).not.toContain("x9Qd");
  });
});
