import { describe, expect, it } from "vitest";
import { accountableWords, actionWords, actorWords, countWords, entryWhatWords, isConfirmed, isValidRetention, listPersonDisplay, personDisplay, personLine, proofLine, prunedNote, retentionCutoff, retentionShort, retentionWords, resultWords, targetKindWords, targetWords } from "./auditWords";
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
      .toBe("This computer · not confirmed by a sign-in · the declared person on this Quark");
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
