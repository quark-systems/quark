import { describe, expect, it } from "vitest";
import { clashWith, envProblem, hostMatches, hostProblem, oldCopiesText, secretsHome, secretsOffText, sentAsOf, usedAgo, usedLine, workerSees, type ProjectSecret } from "./secrets";

const hf: ProjectSecret = {
  id: "sec_hf0001", name: "Hugging Face", env: "HF_TOKEN", hosts: ["huggingface.co", "*.huggingface.co"],
  header: "Authorization", prefix: "Bearer ", mode: "edge", hint: "x9Qa", since: "2026-12-21T00:00:00Z",
};

describe("where secrets are kept", () => {
  it("names the store the daemon says it has", () => {
    expect(secretsHome("local")).toBe("the system keyring or a sealed file on Quark's machine");
    expect(secretsHome("keychain")).toBe("your Keychain");
    expect(secretsHome(undefined)).toBe("your Keychain");
    expect(secretsHome("managed")).toContain("Quark Cluster");
  });

  it("explains a Quark that keeps none, also for a reason it doesn't know", () => {
    expect(secretsOffText("hosted_unchecked")).toContain("anyone who reaches its address");
    expect(secretsOffText("disabled")).toContain("turned that off");
    expect(secretsOffText(undefined)).toBe(secretsOffText("disabled"));
  });

  it("says when old values are left in the keyring", () => {
    expect(oldCopiesText(0)).toBeNull();
    expect(oldCopiesText(1)).toContain("One replaced or removed value");
    expect(oldCopiesText(2)).toContain("2 replaced or removed values");
  });
});

describe("project secrets", () => {
  it("takes only a variable Quark doesn't set itself", () => {
    expect(envProblem("HF_TOKEN")).toBeNull();
    for (const bad of ["", "hf_token", "1X", "GH_TOKEN", "QUARK_X", "AWS_SECRET_ACCESS_KEY", "PATH"]) expect(envProblem(bad)).not.toBeNull();
  });

  it("takes only a service's own host", () => {
    expect(hostProblem("huggingface.co")).toBeNull();
    expect(hostProblem("*.huggingface.co")).toBeNull();
    for (const bad of ["*", "*.co", "https://x.com/a", "github.com", "api.github.com", "acme.atlassian.net", "api.linear.app"]) {
      expect(hostProblem(bad), bad).not.toBeNull();
    }
  });

  it("matches a host to a pattern", () => {
    expect(hostMatches("api.huggingface.co", ["*.huggingface.co"])).toBe(true);
    expect(hostMatches("huggingface.co", ["*.huggingface.co"])).toBe(true);
    expect(hostMatches("evilhuggingface.co", ["*.huggingface.co"])).toBe(false);
  });

  it("finds a secret that goes the same way at the edge", () => {
    const other = { hosts: ["huggingface.co"], header: "authorization", mode: "edge" as const };
    expect(clashWith(other, [hf])?.id).toBe("sec_hf0001");
    expect(clashWith({ ...other, id: "sec_hf0001" }, [hf])).toBeNull();
    expect(clashWith({ ...other, mode: "value" }, [hf])).toBeNull();
    expect(clashWith({ ...other, header: "X-API-Key" }, [hf])).toBeNull();
  });

  it("says what a worker holds and how a secret travels", () => {
    expect(workerSees("HF_TOKEN", "edge", "hf_abcdef")).toBe("HF_TOKEN=quark-edge-secret-…");
    expect(workerSees("HF_TOKEN", "value", "hf_abcdef")).toBe("HF_TOKEN=hf_••••••••cdef");
    expect(usedLine(hf)).toBe("huggingface.co, *.huggingface.co · Authorization: Bearer");
    expect(usedLine({ ...hf, mode: "value" })).toBe("In the worker's environment");
    expect(sentAsOf("Authorization", "Bearer ")).toBe("bearer");
    expect(sentAsOf("X-Other", "")).toBe("other");
  });
});

describe("usedAgo", () => {
  it("does not claim a secret was never used when Quark has no record", () => {
    expect(usedAgo(null)).toBe("No use recorded yet");
    expect(usedAgo(undefined)).toBe("No use recorded yet");
  });

  it("shows how long ago a recorded use was", () => {
    const ago = (minutes: number) => new Date(Date.now() - minutes * 60000).toISOString();
    expect(usedAgo(ago(0))).toBe("used just now");
    expect(usedAgo(ago(12))).toBe("used 12 min ago");
    expect(usedAgo(ago(120))).toBe("used 2 h ago");
  });
});
