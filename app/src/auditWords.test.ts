import { describe, expect, it } from "vitest";
import { accountableWords, actionWords, actorWords, countWords, entryWhatWords, isConfirmed, isValidRetention, listPersonDisplay, missingEntryNotes, personDisplay, personLine, proofLine, prunedNote, retentionCutoff, retentionShort, retentionWords, resultWords, targetKindWords, targetWords } from "./auditWords";
import { auditSearchBody } from "./api/audit";

const person = (over: object = {}) => ({ issuer: "iss", subject: "sub", name: "Ada Lovelace", email: "ada@example.test", proof: "oidc", proven: true, ...over });

describe("proof and people", () => {
  it("confirmed proofs are confirmed by sign-in", () => {
    for (const proof of ["quark_cloud", "oidc", "gateway"]) {
      expect(isConfirmed(person({ proof }))).toBe(true);
      expect(proofLine(person({ proof }))).toBe("✓ confirmed by sign-in");
    }
  });
  it("proven:false is never confirmed, whatever name or proof is sent", () => {
    const p = person({ proven: false, proof: "oidc" });
    expect(isConfirmed(p)).toBe(false);
    expect(proofLine(p)).toBe("✕ not confirmed by a sign-in");
    expect(personLine(p)).toContain("not confirmed by a sign-in");
  });
  it("declared is not confirmed by a sign-in", () => {
    expect(proofLine(person({ proof: "declared", proven: false }))).toBe("✕ not confirmed by a sign-in");
  });
  it("unknown proof claims neither way", () => {
    expect(proofLine(person({ proof: "some_new_proof", proven: true }))).toBe("? Not known how the person was confirmed");
  });
  it("only a declared person is This computer; proven:false without a proof is still a person", () => {
    expect(personDisplay(person({ name: null, email: null, proof: null, proven: false }))).toBe("A person, name not known");
    expect(personDisplay(person({ name: null, email: null, proof: "declared", proven: false }))).toBe("This computer");
  });
  it("name first, then email when there is no name", () => {
    expect(personDisplay(person())).toBe("Ada Lovelace");
    expect(personDisplay(person({ name: null }))).toBe("ada@example.test");
    expect(personDisplay(person({ name: null, email: null, proof: "declared", proven: false }))).toBe("This computer");
  });
  it("actor: device and internal kinds in words, unconfirmed person not confirmed", () => {
    expect(actorWords({ kind: "device", proven: false, device_id: "dev-1" })).toBe("A device");
    expect(actorWords({ kind: "quark", proven: false })).toBe("Quark");
    expect(actorWords({ kind: "person", ...person({ proven: false }) })).toContain("not confirmed by a sign-in");
  });
  it("accountable: asked, owner, declared, not known", () => {
    expect(accountableWords({ source: "asked", ...person() })).toContain("asked for this");
    expect(accountableWords({ source: "owner", ...person() })).toContain("the Project's owner");
    // A declared person reads as this computer, not confirmed, and
    // why they are accountable says so without claiming a sign-in.
    expect(accountableWords({ source: "declared", ...person({ name: null, email: null, proof: "declared", proven: false }) }))
      .toBe("This computer · not confirmed by a sign-in · nobody signs in on this Quark");
    expect(accountableWords({ source: "not_known", proven: false })).toBe("Not known");
    expect(accountableWords({ source: "not_recorded", proven: false })).toBe("Not known");
  });
});

describe("actions, kinds, results", () => {
  it("every documented action", () => {
    const domains = ["secret", "credential", "account_key", "account_host_token", "classifier_key"];
    for (const d of domains) for (const v of ["create", "replace", "change", "change_hosts", "set", "delete"])
      expect(actionWords(`${d}.${v}`)).not.toBe(`${d}.${v}`);
    expect(actionWords("secret.delete")).toBe("Deleted a secret");
    expect(actionWords("secret.change_hosts")).toBe("Changed the hosts of a secret");
    expect(actionWords("auth.sign_in")).toBe("Signed in");
    expect(actionWords("auth.refuse")).toBe("Refused a sign-in");
    expect(actionWords("agent.start")).toBe("Started an agent");
    expect(actionWords("decision.answer")).toBe("Answered a decision");
    expect(actionWords("approval.give")).toBe("Gave an approval");
    expect(actionWords("pr.merge")).toBe("Merged a pull request");
    expect(actionWords("owner.change")).toBe("Changed the Project's owner");
    expect(actionWords("project.delete")).toBe("Deleted a Project");
    expect(actionWords("audit_log.change_retention")).toBe("Changed how long entries are kept");
    expect(actionWords("future.thing")).toBe("future.thing");
  });
  it("unknown action and kind are shown as stored", () => {
    expect(actionWords("future.thing")).toBe("future.thing");
    expect(targetKindWords("future_thing")).toBe("future_thing");
    expect(resultWords("exploded")).toBe("exploded");
  });
  it("results in plain words", () => {
    expect(resultWords("done")).toBe("Done");
    expect(resultWords("failed")).toBe("Failed");
    expect(resultWords("refused")).toBe("Refused");
    expect(resultWords("requested")).toBe("Requested");
  });
  it("count only when more than one", () => {
    expect(countWords(1)).toBeNull();
    expect(countWords(null)).toBeNull();
    expect(countWords(42)).toBe("42 attempts");
  });
});

describe("retention", () => {
  it("limits are 30..3650 whole days or null", () => {
    expect(isValidRetention(30)).toBe(true);
    expect(isValidRetention(365)).toBe(true);
    expect(isValidRetention(3650)).toBe(true);
    expect(isValidRetention(null)).toBe(true);
    for (const bad of [29, 3651, 30.5, "90", undefined, NaN]) expect(isValidRetention(bad)).toBe(false);
  });
  it("words and cutoff", () => {
    expect(retentionWords(null)).toBe("All entries are kept");
    expect(retentionWords(365)).toBe("Entries are kept for 365 days");
    expect(retentionShort(365)).toBe("365 days");
    expect(retentionShort("keep_all")).toBe("keep everything");
    expect(entryWhatWords({ action: "audit_log.change_retention", target_id: "retention:365->90" } as any))
      .toBe("Changed how long entries are kept: 365 days to 90 days");
    expect(entryWhatWords({ action: "audit_log.change_retention", target_id: "retention:90->keep_all" } as any))
      .toBe("Changed how long entries are kept: 90 days to keep everything");
    expect(entryWhatWords({ action: "secret.delete", target_id: "x" } as any)).toBe("Deleted a secret");
  });
  it("web_search actions name the provider and from/to", () => {
    const what = (action: string, target_id: string) => entryWhatWords({ action, target_id } as any);
    expect(what("web_search.key_saved", "tavily")).toBe("Saved a key for Tavily");
    expect(what("web_search.key_replaced", "exa")).toBe("Replaced the key for Exa");
    expect(what("web_search.key_removed", "tavily")).toBe("Removed the key for Tavily");
    expect(what("web_search.enabled", "")).toBe("Turned on web search for OpenCode workers");
    expect(what("web_search.disabled", "")).toBe("Turned off web search for OpenCode workers");
    expect(what("web_search.retried", "exa")).toBe("Tried Exa again");
    expect(what("web_search.provider_changed", "tavily->exa")).toBe("Changed the web search provider from Tavily to Exa");
    expect(what("web_search.provider_changed", "none->tavily")).toBe("Selected Tavily for web search");
    expect(what("web_search.provider_changed", "tavily->other")).toBe("Changed the web search provider from Tavily to other");
    expect(what("web_search.key_saved", "tavily")).toBe("Saved a key for Tavily");
    expect(what("web_search.key_saved", "other")).toBe("Saved a key for other");
    expect(what("web_search.daily_limit_changed", "500->1000")).toBe("Changed the web search daily limit from 500 to 1000");
    expect(what("web_search.daily_limit_changed", "junk")).toBe("Changed the web search daily limit");
  });
  it("target words and retention helpers", () => {
    expect(targetWords({ target_kind: "oidc", target_id: "user-ada" } as any)).toBe("sign-in");
    expect(targetWords({ target_kind: "project_secret", target_id: "sec_1" } as any)).toBe("Project secret sec_1");
    expect(listPersonDisplay(person({ proof: "declared", proven: false }))).toBe("This computer");
    const cut = retentionCutoff(90, new Date("2026-12-28T12:00:00Z"));
    expect(cut.getUTCDate()).toBe(29);
  });
  it("pruned note names the newest deleted time", () => {
    expect(prunedNote(null)).toBeNull();
    const n = prunedNote({ max_deleted_seq: 10, latest_deleted_ts: "2026-01-01T00:00:00Z", total_deleted: 10, pruned_at: "2026-01-02T00:00:00Z" });
    expect(n).toContain("deleted by age");
    expect(n).toContain("10 in all");
  });
});

describe("missing entry notes", () => {
  const pruned = (max_deleted_seq: number) => ({ max_deleted_seq, latest_deleted_ts: "2026-01-01T00:00:00Z", total_deleted: max_deleted_seq, pruned_at: "2026-01-02T00:00:00Z" });
  const seqs = (...ss: number[]) => ss.map((seq) => ({ seq }));
  it("no hole, no note", () => {
    expect(missingEntryNotes(seqs(49, 48, 47), pruned(40), false)).toEqual([]);
    expect(missingEntryNotes(seqs(47, 48, 49), pruned(40), false)).toEqual([]);
    expect(missingEntryNotes(seqs(49), pruned(40), false)).toEqual([]);
    expect(missingEntryNotes([], pruned(40), false)).toEqual([]);
  });
  it("one missing, singular", () => {
    expect(missingEntryNotes(seqs(49, 47, 46), pruned(40), false))
      .toEqual([{ index: 0, count: 1, text: "1 entry is missing here. It was not deleted by age." }]);
  });
  it("several missing, plural, in either order", () => {
    expect(missingEntryNotes(seqs(49, 45), pruned(40), false)[0].count).toBe(3);
    expect(missingEntryNotes(seqs(45, 49), pruned(40), false)[0].text)
      .toBe("3 entries are missing here. They were not deleted by age.");
    expect(missingEntryNotes(seqs(49, 47, 44), pruned(40), false).map((n) => n.index)).toEqual([0, 1]);
  });
  it("a hole partly below max_deleted_seq counts only numbers above it", () => {
    // 41..44 below/at 44 are age deletions; 45, 46 above are not.
    expect(missingEntryNotes(seqs(47, 40), pruned(44), false))
      .toEqual([{ index: 0, count: 2, text: "2 entries are missing here. They were not deleted by age." }]);
    expect(missingEntryNotes(seqs(44, 40), pruned(44), false)).toEqual([]);
    expect(missingEntryNotes(seqs(45, 43), pruned(44), false)).toEqual([]);
  });
  it("a hole across a page boundary is found in the joined list", () => {
    // First page 49, 48, 47; second page 45, 44 — 46 lies between pages.
    expect(missingEntryNotes(seqs(49, 48, 47, 45, 44), pruned(40), false))
      .toEqual([{ index: 2, count: 1, text: "1 entry is missing here. It was not deleted by age." }]);
  });
  it("nothing while a filter is on", () => {
    expect(missingEntryNotes(seqs(49, 47), pruned(40), true)).toEqual([]);
  });
  it("pruned null (nothing ever deleted by age) counts every hole in full", () => {
    expect(missingEntryNotes(seqs(49, 47), null, false))
      .toEqual([{ index: 0, count: 1, text: "1 entry is missing here. It was not deleted by age." }]);
    expect(missingEntryNotes(seqs(49, 45), null, false)[0].count).toBe(3);
  });
  it("nothing when the pruned field is absent, without seq, or out of order", () => {
    expect(missingEntryNotes(seqs(49, 47), undefined, false)).toEqual([]);
    expect(missingEntryNotes([{ seq: 49 }, {} as { seq: number }], pruned(40), false)).toEqual([]);
    expect(missingEntryNotes([{ seq: 49 }, { seq: 47.5 }], pruned(40), false)).toEqual([]);
    expect(missingEntryNotes(seqs(49, 47, 48), pruned(40), false)).toEqual([]);
    expect(missingEntryNotes(seqs(47, 47), pruned(40), false)).toEqual([]);
  });
});

describe("missing entry notes at the start of the log", () => {
  const pruned = (max_deleted_seq: number) => ({ max_deleted_seq, latest_deleted_ts: "2026-01-01T00:00:00Z", total_deleted: max_deleted_seq, pruned_at: "2026-01-02T00:00:00Z" });
  const seqs = (...ss: number[]) => ss.map((seq) => ({ seq }));
  it("newest first, all pages loaded: after the last entry", () => {
    expect(missingEntryNotes(seqs(10, 9, 8), pruned(5), false, { order: "newest", hasMore: false }))
      .toEqual([{ index: 2, count: 2, text: "2 entries are missing here. They were not deleted by age." }]);
  });
  it("newest first, more pages to load: nothing yet", () => {
    expect(missingEntryNotes(seqs(10, 9, 8), pruned(5), false, { order: "newest", hasMore: true })).toEqual([]);
  });
  it("oldest first: before the first entry, even with more pages", () => {
    expect(missingEntryNotes(seqs(8, 9, 10), pruned(5), false, { order: "oldest", hasMore: true }))
      .toEqual([{ index: -1, count: 2, text: "2 entries are missing here. They were not deleted by age." }]);
  });
  it("pruned null counts from 1", () => {
    expect(missingEntryNotes(seqs(3, 2), null, false, { order: "newest", hasMore: false })[0].count).toBe(1);
    expect(missingEntryNotes(seqs(2, 3), null, false, { order: "oldest", hasMore: false })[0].index).toBe(-1);
  });
  it("oldest entry below the mark, or exactly mark + 1: nothing", () => {
    expect(missingEntryNotes(seqs(6, 5, 4), pruned(5), false, { order: "newest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(4, 5, 6), pruned(5), false, { order: "oldest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(7, 6), pruned(5), false, { order: "newest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(6, 7), pruned(5), false, { order: "oldest", hasMore: false })).toEqual([]);
  });
  it("one entry only, and an empty list", () => {
    expect(missingEntryNotes(seqs(10), pruned(5), false, { order: "newest", hasMore: false }))
      .toEqual([{ index: 0, count: 4, text: "4 entries are missing here. They were not deleted by age." }]);
    expect(missingEntryNotes(seqs(10), pruned(5), false, { order: "oldest", hasMore: false })[0].index).toBe(-1);
    expect(missingEntryNotes(seqs(10), pruned(5), false, { order: "newest", hasMore: true })).toEqual([]);
    expect(missingEntryNotes([], pruned(5), false, { order: "newest", hasMore: false })).toEqual([]);
  });
  it("nothing with a filter, an absent pruned, or numbers out of order", () => {
    expect(missingEntryNotes(seqs(10, 9), pruned(5), true, { order: "newest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(10, 9), undefined, false, { order: "newest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(9, 10), pruned(5), false, { order: "newest", hasMore: false })).toEqual([]);
    expect(missingEntryNotes(seqs(10, 8, 9), pruned(5), false, { order: "newest", hasMore: false })).toEqual([]);
  });
});

describe("search body building", () => {
  it("person filter only whole, paging and order, numbers stay numbers", () => {
    expect(auditSearchBody({ issuer: "i" })).toEqual({});
    expect(auditSearchBody({ issuer: "i", subject: "s", before: 42, limit: 50 })).toEqual({ before: 42, limit: 50, issuer: "i", subject: "s" });
    expect(auditSearchBody({ order: "oldest", after: 3 })).toEqual({ order: "oldest", after: 3 });
    expect(auditSearchBody({ order: "newest" })).toEqual({});
    expect(auditSearchBody({ from: "2026-01-01T00:00:00Z", to: "2026-02-01T00:00:00Z", action: "secret." }))
      .toEqual({ action: "secret.", from: "2026-01-01T00:00:00Z", to: "2026-02-01T00:00:00Z" });
  });
});
