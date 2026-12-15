import { describe, expect, it } from "vitest";
import { MY_AGENTS, myAgentLine } from "./MyAgents";

const claude = MY_AGENTS.find((a) => a.kind === "claude")!;

describe("a person's agent, in one line", () => {
  it("says what connecting takes", () => {
    expect(myAgentLine(claude, undefined, true)).toBe("Use your own Claude subscription");
    expect(myAgentLine(claude, undefined, false, "Acme Robotics")).toBe("Acme Robotics doesn't allow it");
  });
  it("says when it works from a sign-in kept only in this runtime", () => {
    expect(myAgentLine(claude, undefined, true, undefined, { hint: "…bgAA" })).toBe("Connected in this runtime with a token ending …bgAA · not saved to your account yet");
    expect(myAgentLine(claude, undefined, true, undefined, {})).toBe("Connected in this runtime · not saved to your account yet");
    // A sign-in kept with the account wins.
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, true, undefined, { hint: "…bgAA" })).toBe("Connected with your Claude subscription");
  });
  it("says how it is connected, and only what is known", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, true)).toBe("Connected with your Claude subscription");
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null, projects: 1 }, true)).toBe("Connected with your Claude subscription · used by 1 project");
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null }, false, "Acme Robotics")).toBe("Connected with your Claude subscription · not allowed in Acme Robotics");
  });
  it("asks for a reconnect when the vendor stopped accepting it", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "", since: null, state: "broken" }, true)).toBe("Anthropic stopped accepting your Claude subscription. Connect it again.");
  });
  it("never shows any part of the stored secret", () => {
    expect(myAgentLine(claude, { kind: "claude", hint: "x9Qd", since: null }, true)).not.toContain("x9Qd");
  });
});
