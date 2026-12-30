import { describe, expect, test } from "vitest";
import type { Accountable, PersonSnapshot, StartedBy } from "./api/attribution";
import { accountableLine, agentKindWords, attributionLines, generationCauseWords, generationSubject, plainStart, proofWords, startedByLine, taskViewShows } from "./attribution";

const signedIn = (over: Partial<PersonSnapshot> = {}): PersonSnapshot =>
  ({ id: "per_ada", name: "Ada Lovelace", proof: "quark_cloud", ...over });
const declared = (over: Partial<PersonSnapshot> = {}): PersonSnapshot =>
  ({ id: "per_local", name: null, proof: "declared", ...over });

describe("proofWords", () => {
  test.each(["quark_cloud", "oidc", "gateway"])("%s is confirmed by sign-in", (proof) => expect(proofWords(signedIn({ proof }))).toBe("confirmed by sign-in"));
  test("declared is not confirmed by a sign-in", () => expect(proofWords(declared())).toBe("not confirmed by a sign-in"));
  test("an unknown proof claims neither way", () => expect(proofWords(signedIn({ proof: "some-new-proof" }))).toBe("not known how the person was confirmed"));
  test("no person", () => expect(proofWords(null)).toBe("not known how the person was confirmed"));
});

describe("accountableLine", () => {
  test("absent, null and no person are Not known", () => {
    expect(accountableLine(undefined)).toEqual({ label: "Accountable", detail: "Not known", short: "Not known" });
    expect(accountableLine(null)).toEqual({ label: "Accountable", detail: "Not known", short: "Not known" });
    expect(accountableLine({ source: "asked" })).toEqual({ label: "Accountable", detail: "Not known", short: "Not known" });
    expect(accountableLine({ source: "owner", person: null })).toEqual({ label: "Accountable", detail: "Not known", short: "Not known" });
  });
  test("asked, on a task: full detail, proof alone as short", () => {
    expect(accountableLine({ source: "asked", person: signedIn() }, "task")).toEqual({
      label: "Accountable", name: "Ada Lovelace",
      detail: "asked for this task · confirmed by sign-in", short: "confirmed by sign-in",
    });
  });
  test("asked, on a Project", () => {
    expect(accountableLine({ source: "asked", person: signedIn() }, "project")?.detail).toBe("asked for this Project · confirmed by sign-in");
  });
  test("owner: task start vs Project creation", () => {
    expect(accountableLine({ source: "owner", person: signedIn() }, "task")?.detail).toBe("the Project's owner when this task started · confirmed by sign-in");
    expect(accountableLine({ source: "owner", person: signedIn() }, "project")?.detail).toBe("the Project's owner when this Project was created · confirmed by sign-in");
  });
  test("declared is this computer, not confirmed", () => {
    expect(accountableLine({ source: "declared", person: declared() })).toEqual({
      label: "Accountable", name: "This computer", detail: "not confirmed by a sign-in", short: "not confirmed by a sign-in",
    });
  });
  test("declared without a person is still This computer", () => {
    expect(accountableLine({ source: "declared" })).toEqual({
      label: "Accountable", name: "This computer", detail: "not confirmed by a sign-in", short: "not confirmed by a sign-in",
    });
  });
  test("a declared person is This computer even when a name is sent", () => {
    expect(accountableLine({ source: "declared", person: declared({ name: "Someone Named" }) })?.name).toBe("This computer");
    expect(accountableLine({ source: "asked", person: declared({ name: "Someone Named" }) })?.name).toBe("This computer");
  });
  test("not_known is Not known", () => {
    expect(accountableLine({ source: "not_known" })).toEqual({ label: "Accountable", detail: "Not known", short: "Not known" });
  });
  test("an unknown source with a person is shown, not guessed at", () => {
    const l = accountableLine({ source: "brand-new-source", person: signedIn() });
    expect(l?.name).toBe("Ada Lovelace");
    expect(l?.detail).toBe("not known why · confirmed by sign-in");
  });
  test("missing name: the proof once, in the name's place", () => {
    expect(accountableLine({ source: "asked", person: signedIn({ name: null }) })).toEqual({
      label: "Accountable", detail: "a person confirmed by sign-in, name not known",
      short: "a person confirmed by sign-in, name not known",
    });
    expect(accountableLine({ source: "asked", person: signedIn({ name: null, proof: "new-proof" }) })?.detail)
      .toBe("a person, name not known · not known how the person was confirmed");
  });
});

describe("startedByLine", () => {
  test("absent and null are nothing", () => {
    expect(startedByLine(undefined)).toBeNull();
    expect(startedByLine(null)).toBeNull();
  });
  test("person, confirmed: name and proof only", () => {
    expect(startedByLine({ kind: "person", person: signedIn() })).toEqual({
      label: "Started by", name: "Ada Lovelace", detail: "confirmed by sign-in", short: "confirmed by sign-in",
    });
  });
  test("person without a name says so, proof once", () => {
    expect(startedByLine({ kind: "person", person: signedIn({ name: null }) })?.detail)
      .toBe("a person confirmed by sign-in, name not known");
    expect(startedByLine({ kind: "person", person: signedIn({ name: null, proof: "new-proof" }) })?.detail)
      .toBe("a person, name not known · not known how the person was confirmed");
  });
  test("a declared person is This computer even when a name is sent", () => {
    expect(startedByLine({ kind: "person", person: declared({ name: "Someone Named" }) })?.name).toBe("This computer");
  });
  test("person with an unknown proof claims neither way", () => {
    expect(startedByLine({ kind: "person", person: signedIn({ proof: "new-proof" }) })?.detail).toBe("not known how the person was confirmed");
  });
  test("coordinator never shows its generation id", () => {
    expect(startedByLine({ kind: "coordinator" })?.detail).toBe("the coordinator");
    expect(startedByLine({ kind: "coordinator", ref: "gen-9" })?.detail).toBe("the coordinator");
  });
  test("automatic_rule never shows the raw rule id", () => {
    expect(startedByLine({ kind: "automatic_rule", ref: "rule-42" })?.detail).toBe("an automatic rule");
  });
  test("issue_tracker shows the tracker name", () => {
    expect(startedByLine({ kind: "issue_tracker", ref: "GitHub" })?.detail).toBe("the issue tracker GitHub");
    expect(startedByLine({ kind: "issue_tracker" })?.detail).toBe("an issue tracker");
  });
  test("quark: Spawn says nothing extra, others in reader words", () => {
    expect(startedByLine({ kind: "quark", ref: "Spawn" })?.detail).toBe("Quark");
    expect(startedByLine({ kind: "quark", ref: "Relaunch" })?.detail).toBe("Quark · relaunched");
    expect(startedByLine({ kind: "quark", ref: "Recover" })?.detail).toBe("Quark · recovered");
    expect(startedByLine({ kind: "quark", ref: "Wake" })?.detail).toBe("Quark · woken");
    expect(startedByLine({ kind: "quark", ref: "NewCause" })?.detail).toBe("Quark");
  });
  test("quark: the daemon's lower-case refs read the same, plus review and verification", () => {
    expect(startedByLine({ kind: "quark", ref: "spawn" })?.detail).toBe("Quark");
    expect(startedByLine({ kind: "quark", ref: "relaunch" })?.detail).toBe("Quark · relaunched");
    expect(startedByLine({ kind: "quark", ref: "recover" })?.detail).toBe("Quark · recovered");
    expect(startedByLine({ kind: "quark", ref: "wake" })?.detail).toBe("Quark · woken");
    expect(startedByLine({ kind: "quark", ref: "review" })?.detail).toBe("Quark · review");
    expect(startedByLine({ kind: "quark", ref: "verification" })?.detail).toBe("Quark · verification");
    expect(startedByLine({ kind: "quark", ref: "unknown" })?.detail).toBe("Quark");
  });
  test("unknown and unknown kinds are Not known", () => {
    for (const kind of ["unknown", "brand-new-kind"]) {
      expect(startedByLine({ kind })).toEqual({ label: "Started by", detail: "Not known", short: "Not known" });
    }
  });
});

describe("attributionLines", () => {
  test("accountable first, then started by", () => {
    expect(attributionLines({ kind: "coordinator" }, { source: "owner", person: signedIn() }).map((l) => l.label))
      .toEqual(["Accountable", "Started by"]);
  });
  test("absent accountable still shows as Not known beside a known starter", () => {
    expect(attributionLines({ kind: "coordinator" }, undefined)).toEqual([
      { label: "Accountable", detail: "Not known", short: "Not known" },
      { label: "Started by", detail: "the coordinator", short: "the coordinator" },
    ]);
  });
  test("the same person who asked and started it is said once", () => {
    const lines = attributionLines({ kind: "person", person: signedIn() }, { source: "asked", person: signedIn() });
    expect(lines).toHaveLength(1);
    expect(lines[0]).toEqual({
      label: "Accountable", name: "Ada Lovelace",
      detail: "asked for this task and started it · confirmed by sign-in",
      short: "confirmed by sign-in · asked for this task",
    });
  });
  test("the declared person in both is said once", () => {
    const lines = attributionLines({ kind: "person", person: declared() }, { source: "declared", person: declared() });
    expect(lines).toHaveLength(1);
    expect(lines[0]).toEqual({ label: "Accountable", name: "This computer", detail: "not confirmed by a sign-in", short: "not confirmed by a sign-in" });
  });
  test("declared in both is said once even when accountable has no person", () => {
    const lines = attributionLines({ kind: "person", person: declared() }, { source: "declared" });
    expect(lines).toHaveLength(1);
    expect(lines[0].name).toBe("This computer");
  });
  test("a confirmed starter beside declared accountable keeps both lines", () => {
    for (const accountable of [{ source: "declared" }, { source: "declared", person: declared() }]) {
      const lines = attributionLines({ kind: "person", person: signedIn() }, accountable);
      expect(lines).toHaveLength(2);
      expect(lines[0]).toMatchObject({ label: "Accountable", name: "This computer" });
      expect(lines[1]).toMatchObject({ label: "Started by", name: "Ada Lovelace", detail: "confirmed by sign-in" });
    }
  });
  test("a missing id on both never counts as the same person", () => {
    const a = signedIn({ id: undefined as unknown as string });
    const b = signedIn({ id: undefined as unknown as string });
    expect(attributionLines({ kind: "person", person: a }, { source: "asked", person: b })).toHaveLength(2);
  });
  test("the same person with no name is said once, proof once", () => {
    const lines = attributionLines({ kind: "person", person: signedIn({ name: null }) }, { source: "asked", person: signedIn({ name: null }) });
    expect(lines).toHaveLength(1);
    expect(lines[0].short).toBe("a person confirmed by sign-in, name not known · asked for this task");
  });
  test("an empty id never counts as the same person", () => {
    expect(attributionLines({ kind: "person", person: signedIn({ id: "" }) }, { source: "asked", person: signedIn({ id: "" }) })).toHaveLength(2);
  });
  test("a different person who started it stays a second line", () => {
    expect(attributionLines({ kind: "person", person: signedIn({ id: "per_other" }) }, { source: "asked", person: signedIn() })).toHaveLength(2);
  });
});

describe("agent generation words", () => {
  test("kinds by name, anything else just an agent", () => {
    expect(agentKindWords("coordinator")).toBe("Coordinator");
    expect(agentKindWords("worker")).toBe("Worker");
    expect(agentKindWords("reviewer")).toBe("Reviewer");
    expect(agentKindWords("verifier")).toBe("Verifier");
    expect(agentKindWords("unknown")).toBe("Agent");
    expect(agentKindWords("brand-new-kind")).toBe("Agent");
    expect(agentKindWords(undefined)).toBe("Agent");
  });
  test("causes in reader words, unknown claims nothing", () => {
    expect(generationCauseWords("spawn")).toBe("started");
    expect(generationCauseWords("relaunch")).toBe("relaunched");
    expect(generationCauseWords("recover")).toBe("recovered");
    expect(generationCauseWords("wake")).toBe("woken");
    expect(generationCauseWords("unknown")).toBe("not known how it started");
    expect(generationCauseWords(undefined)).toBe("not known how it started");
  });
  test("coordinator generations have their own subject, others of the task", () => {
    expect(generationSubject("coordinator")).toBe("coordinator");
    expect(generationSubject("worker")).toBe("task");
    expect(generationSubject("reviewer")).toBe("task");
    expect(generationSubject("verifier")).toBe("task");
  });
  test("a coordinator's asked wording uses the Project, its owner the start", () => {
    expect(accountableLine({ source: "asked", person: signedIn() }, generationSubject("coordinator"))?.detail)
      .toBe("asked for this Project · confirmed by sign-in");
    expect(accountableLine({ source: "owner", person: signedIn() }, generationSubject("coordinator"))?.detail)
      .toBe("the Project's owner when this agent started · confirmed by sign-in");
  });
  test("a hand-over: the Project keeps its first owner, a later coordinator start names the new one", () => {
    const ada = signedIn();
    const bob = signedIn({ id: "per_bob", name: "Bob Stone" });
    // The Project itself: created under Ada.
    expect(accountableLine({ source: "owner", person: ada }, "project")?.detail)
      .toBe("the Project's owner when this Project was created · confirmed by sign-in");
    // A coordinator started after the hand-over: Bob, at the start.
    expect(accountableLine({ source: "owner", person: bob }, generationSubject("coordinator"))?.detail)
      .toBe("the Project's owner when this agent started · confirmed by sign-in");
  });
  test("a worker's owner is still the owner when its task started", () => {
    expect(accountableLine({ source: "owner", person: signedIn() }, generationSubject("worker"))?.detail)
      .toBe("the Project's owner when this task started · confirmed by sign-in");
  });
});

describe("taskViewShows (the quiet rule)", () => {
  test("nothing when accountable is absent, not known or declared, whatever started it", () => {
    expect(taskViewShows({ kind: "coordinator" }, undefined)).toBe(false);
    expect(taskViewShows({ kind: "coordinator" }, { source: "not_known" })).toBe(false);
    expect(taskViewShows({ kind: "coordinator" }, { source: "declared" })).toBe(false);
    expect(taskViewShows({ kind: "automatic_rule", ref: "r" }, { source: "declared" })).toBe(false);
    expect(taskViewShows({ kind: "quark", ref: "Spawn" }, undefined)).toBe(false);
  });
  test("asked or owner with a declared person stays quiet", () => {
    expect(taskViewShows({ kind: "coordinator" }, { source: "asked", person: declared() })).toBe(false);
    expect(taskViewShows({ kind: "coordinator" }, { source: "owner", person: declared() })).toBe(false);
  });
  test("shown when accountable has a confirmed person (asked or owner)", () => {
    expect(taskViewShows({ kind: "coordinator" }, { source: "asked", person: signedIn() })).toBe(true);
    expect(taskViewShows({ kind: "coordinator" }, { source: "owner", person: signedIn() })).toBe(true);
  });
  test("shown when started_by holds a person confirmed by a sign-in, even with declared accountable", () => {
    expect(taskViewShows({ kind: "person", person: signedIn() }, { source: "declared" })).toBe(true);
  });
  test("an unknown source or proof with a person is shown", () => {
    expect(taskViewShows(undefined, { source: "brand-new-source", person: signedIn() })).toBe(true);
    expect(taskViewShows({ kind: "person", person: signedIn({ proof: "new-proof" }) }, { source: "asked", person: signedIn({ proof: "new-proof" }) })).toBe(true);
  });
  test("a declared starter alone does not show", () => {
    expect(taskViewShows({ kind: "person", person: declared() }, { source: "declared" })).toBe(false);
  });
});

describe("plainStart", () => {
  test("declared, not known, missing and unknown are plain", () => {
    expect(plainStart({ kind: "coordinator" }, { source: "declared", person: declared() })).toBe(true);
    expect(plainStart({ kind: "coordinator" }, { source: "not_known" })).toBe(true);
    expect(plainStart(undefined, undefined)).toBe(true);
    expect(plainStart({ kind: "unknown" }, { source: "unknown" })).toBe(true);
    expect(plainStart({ kind: "person", person: declared() }, { source: "asked", person: declared() })).toBe(true);
  });
  test("a confirmed person is not plain, whatever the other side says", () => {
    expect(plainStart({ kind: "coordinator" }, { source: "asked", person: signedIn() })).toBe(false);
    expect(plainStart({ kind: "person", person: signedIn() }, { source: "declared" })).toBe(false);
    expect(plainStart(undefined, { source: "brand-new-source", person: signedIn() })).toBe(false);
  });
  test("a person with a proof this version does not know is not plain", () => {
    expect(plainStart({ kind: "coordinator" }, { source: "asked", person: signedIn({ name: "Ada", proof: "new-proof" }) })).toBe(false);
    expect(plainStart({ kind: "person", person: signedIn({ name: "Ada", proof: "new-proof" }) }, { source: "asked", person: signedIn({ name: "Ada", proof: "new-proof" }) })).toBe(false);
  });
});
