import { describe, expect, it } from "vitest";
import { compactedSince, compactionFacts, summarySections } from "./compaction";

describe("summarySections", () => {
  it("splits Kiro's headings into tabs, with short labels", () => {
    const s = summarySections("## Overview\nI'm the coordinator.\n\n## Goal\nShip.\n\n```\n## not a heading\n```\n\n## Appendix - Conversation Outline\n- user: hi");
    expect(s.map((x) => x.label)).toEqual(["Overview", "Goal", "Appendix"]);
    expect(s[1].body).toBe("Ship.\n\n```\n## not a heading\n```");
    expect(s[2].title).toBe("Appendix - Conversation Outline");
  });

  it("uses the highest heading level that repeats, and keeps a preface", () => {
    const s = summarySections("Intro line.\n\n# Summary\n## A\nx\n## B\ny");
    expect(s.map((x) => x.label)).toEqual(["Summary", "A", "B"]);
    expect(s[0].body).toBe("Intro line.\n\n# Summary");
  });

  it("splits Claude Code's numbered sections", () => {
    const s = summarySections("Summary:\n1. Primary Request and Intent:\n   Ship it.\n\n2. Key Technical Concepts:\n   - Rust");
    expect(s.map((x) => x.label)).toEqual(["Summary", "Primary Request and Intent", "Key Technical Concepts"]);
    expect(s[1].body).toBe("Ship it.");
  });

  it("keeps prose without headings as one section", () => {
    expect(summarySections("We fixed the bug and opened a PR.")).toEqual([
      { title: "Summary", label: "Summary", body: "We fixed the bug and opened a PR." },
    ]);
    expect(summarySections("  ")).toEqual([]);
  });
});

describe("compactionFacts", () => {
  it("says who compacted, why and how much", () => {
    expect(compactionFacts({ harness: "Claude Code", trigger: "auto", tokens_before: 167450 })).toEqual(["Claude Code", "on its own", "at 167k tokens"]);
    expect(compactionFacts({ harness: "Claude Code", tokens_before: 167450, tokens_after: 12000 })).toEqual(["Claude Code", "context 167k → 12k tokens"]);
    expect(compactionFacts({ harness: "Kiro", messages_before: 7335 })).toEqual(["Kiro", "replaced 7,335 earlier messages"]);
    expect(compactionFacts(undefined)).toEqual([]);
  });
});

describe("compactedSince", () => {
  const since = Date.parse("2026-12-06T20:00:10Z");
  it("is the compaction under way when recorded after it began", () => {
    expect(compactedSince("2026-12-06T20:00:40Z", since)).toBe(true);
    expect(compactedSince("2026-12-06T20:00:09Z", since)).toBe(true);
  });
  it("is an earlier compaction when recorded before", () => {
    expect(compactedSince("2026-12-06T19:00:00Z", since)).toBe(false);
    expect(compactedSince(null, since)).toBe(false);
    expect(compactedSince("2026-12-06T20:00:40Z", undefined)).toBe(false);
  });
});
