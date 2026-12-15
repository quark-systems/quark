import { describe, expect, it } from "vitest";
import { addTokens, avatarSrc, initials, inviteeKind, middleTruncate, setupProgress, splitTokens, typedMatches } from "./text";

describe("initials", () => {
  it("takes the first and last word", () => {
    expect(initials("Sam Rivera")).toBe("SR");
    expect(initials("Dana van der Okafor")).toBe("DO");
    expect(initials("@mattsanchez")).toBe("M");
    expect(initials("sam-rivera")).toBe("SR");
    expect(initials("  ")).toBe("?");
  });
});

describe("avatarSrc", () => {
  it("asks for twice the drawn size", () => {
    expect(avatarSrc(24, { login: "@sam-rivera" })).toBe("https://github.com/sam-rivera.png?size=48");
    expect(avatarSrc(40, { avatarUrl: "https://avatars.githubusercontent.com/u/1?v=4" })).toBe("https://avatars.githubusercontent.com/u/1?v=4&s=80");
  });
  it("gives nothing for a name that is not a GitHub username", () => {
    expect(avatarSrc(24, { login: "sam/../x" })).toBeNull();
    expect(avatarSrc(24, {})).toBeNull();
    expect(avatarSrc(24, { avatarUrl: "not a url" })).toBeNull();
  });
});

describe("middleTruncate", () => {
  it("keeps both ends", () => {
    const out = middleTruncate("https://quark.example/join/7Hq2aaaaaaaaaaaaaaaaaaaaaaaaaax9", 36);
    expect([...out]).toHaveLength(36);
    expect(out.startsWith("https://quark.example/join/")).toBe(true);
    expect(out.endsWith("x9")).toBe(true);
    expect(out).toContain("…");
  });
  it("leaves a short value alone", () => { expect(middleTruncate("short")).toBe("short"); });
});

describe("tokens", () => {
  it("splits a pasted list", () => {
    expect(splitTokens("@sam-rivera, jo@acme.example\nleo;  dana ")).toEqual(["@sam-rivera", "jo@acme.example", "leo", "dana"]);
  });
  it("skips repeats whatever their case", () => {
    expect(addTokens(["Sam"], ["sam", "jo", "JO"])).toEqual(["Sam", "jo"]);
  });
  it("tells usernames from emails from neither", () => {
    expect(inviteeKind("@sam-rivera")).toBe("github");
    expect(inviteeKind("sam")).toBe("github");
    expect(inviteeKind("jo@acme.example")).toBe("email");
    expect(inviteeKind("leo@")).toBeNull();
    expect(inviteeKind("-leo")).toBeNull();
    expect(inviteeKind("a--b")).toBeNull();
    expect(inviteeKind("a".repeat(40))).toBeNull();
  });
});

describe("typedMatches", () => {
  it("needs the exact name", () => {
    expect(typedMatches(" Acme Robotics ", "Acme Robotics")).toBe(true);
    expect(typedMatches("acme robotics", "Acme Robotics")).toBe(false);
    expect(typedMatches("", "")).toBe(false);
  });
});

describe("setupProgress", () => {
  it("counts done steps", () => {
    expect(setupProgress(["done", "current", "todo", "todo"])).toEqual({ done: 1, total: 4, share: 0.25, words: "1 of 4 done" });
    expect(setupProgress([]).share).toBe(0);
  });
});
