// Turns the `started_by` / `accountable` snapshots into words. Pure, so every kind,
// source and proof is unit-tested. Rules (app/GLOSSARY.md, "People and work"):
// - Absent, null, `not_known` and `unknown` all mean "not known".
// - A proof says whether the person was confirmed by a sign-in: known proofs are
//   "confirmed by sign-in", `declared` is "not confirmed by a sign-in", and an
//   unknown proof is "not known how the person was confirmed" (never claimed either way).
// - A declared person is always "This computer", name or not.
// - A person's `id` is only for telling two entries are the same person; never
//   show it. A missing name is normal and is said plainly, without repeating the proof.
// - Never show a raw internal id from `ref` (a rule id, a coordinator generation id);
//   only the tracker name (`issue_tracker`) and the `quark` cause, in reader words.
//   `Spawn` is just "Quark".
// - When the same person asked for the work and started it, say it once.
import type { Accountable, PersonSnapshot, StartedBy } from "./api/attribution";

export interface AttributionLine {
  /** The label, e.g. "Accountable" or "Started by". */
  label: string;
  /** The person or starter's name, when there is one to show. */
  name?: string;
  /** The full detail, for settings and for the task line's hover text. */
  detail: string;
  /** The short detail for the visible task line: the proof alone for a person,
   *  so the proof sits straight after the name and the starter stays visible. */
  short: string;
}

/** What the words speak of: a task, the Project itself, or a
 *  coordinator's own start (whose owner is recorded at each launch). */
export type AttributionSubject = "task" | "project" | "coordinator";

const KNOWN_PROOFS = ["quark_cloud", "oidc", "gateway"];

/** Whether a proof is a known sign-in proof. */
export const isConfirmedProof = (p: PersonSnapshot | null | undefined) => !!p && KNOWN_PROOFS.includes(p.proof);

/** How a person was confirmed, in words; unknown proofs claim neither way. */
export function proofWords(person: PersonSnapshot | null | undefined): string {
  if (!person) return "not known how the person was confirmed";
  if (KNOWN_PROOFS.includes(person.proof)) return "confirmed by sign-in";
  if (person.proof === "declared") return "not confirmed by a sign-in";
  return "not known how the person was confirmed";
}

/** A person's display name, or null when there is none to show. */
export function personName(person: PersonSnapshot | null | undefined): string | null {
  const name = person?.name?.trim();
  return name ? name : null;
}

/** The words for a person with no name: the proof once, in the name's place. */
function noNameWords(person: PersonSnapshot): string {
  return KNOWN_PROOFS.includes(person.proof)
    ? "a person confirmed by sign-in, name not known"
    : "a person, name not known · not known how the person was confirmed";
}

/** A declared person is always "This computer"; otherwise their name, else nothing. */
function displayName(person: PersonSnapshot | null | undefined): string | undefined {
  if (person?.proof === "declared") return "This computer";
  return personName(person) ?? undefined;
}

/** A person line: name (or "This computer"), then why, then the proof wording.
 *  With no name the words carry the proof once, in the name's place. */
function personLine(label: string, person: PersonSnapshot, why: string): AttributionLine {
  const name = displayName(person);
  if (name) {
    const proof = proofWords(person);
    return { label, name, detail: `${why} · ${proof}`, short: proof };
  }
  const words = noNameWords(person);
  return { label, detail: words, short: words };
}

const notKnown = (label: string): AttributionLine => ({ label, detail: "Not known", short: "Not known" });

const askedWhy = (subject: AttributionSubject) => subject === "task" ? "asked for this task" : "asked for this Project";
const ownerWhy = (subject: AttributionSubject) =>
  subject === "task" ? "the Project's owner when this task started"
    : subject === "coordinator" ? "the Project's owner when this agent started"
      : "the Project's owner when this Project was created";

/** The `accountable` snapshot as words. Absent, null, no person, `not_known` and
 *  unknown sources without a person are all "Not known", so settings always shows it. */
export function accountableLine(a: Accountable | null | undefined, subject: AttributionSubject = "task"): AttributionLine {
  // `declared` is "This computer" even when the schema's optional person is absent.
  if (a?.source === "declared") {
    return { label: "Accountable", name: "This computer", detail: "not confirmed by a sign-in", short: "not confirmed by a sign-in" };
  }
  if (!a?.person) return notKnown("Accountable");
  switch (a.source) {
    case "asked": return personLine("Accountable", a.person, askedWhy(subject));
    case "owner": return personLine("Accountable", a.person, ownerWhy(subject));
    case "not_known": return notKnown("Accountable");
    default: // A source this version does not know, with a person: shown, not guessed at.
      return personLine("Accountable", a.person, "not known why");
  }
}

// The daemon writes `started_by.ref` for a Quark start in lower case
// (`spawn`, `relaunch`, `recover`, `wake`, `review`, `verification`);
// the capitalised forms are kept for older records.
const CAUSES: Record<string, string> = {
  relaunch: "relaunched", recover: "recovered", wake: "woken",
  review: "review", verification: "verification",
  Relaunch: "relaunched", Recover: "recovered", Wake: "woken",
  Review: "review", Verification: "verification",
};

/** The `started_by` snapshot as words. */
export function startedByLine(s: StartedBy | null | undefined): AttributionLine | null {
  if (!s) return null;
  switch (s.kind) {
    case "person": {
      if (!s.person) return null;
      const name = displayName(s.person);
      if (name) {
        const proof = proofWords(s.person);
        return { label: "Started by", name, detail: proof, short: proof };
      }
      const words = noNameWords(s.person);
      return { label: "Started by", detail: words, short: words };
    }
    case "coordinator":
      return { label: "Started by", detail: "the coordinator", short: "the coordinator" };
    case "automatic_rule":
      return { label: "Started by", detail: "an automatic rule", short: "an automatic rule" };
    case "issue_tracker": {
      const name = s.ref?.trim();
      const detail = name ? `the issue tracker ${name}` : "an issue tracker";
      return { label: "Started by", detail, short: detail };
    }
    case "quark": {
      const cause = s.ref ? CAUSES[s.ref] : undefined;
      const detail = cause ? `Quark · ${cause}` : "Quark";
      return { label: "Started by", detail, short: detail };
    }
    default: // "unknown" and anything new
      return notKnown("Started by");
  }
}

/** The same person only when both carry a non-empty `id` and they match. */
const samePerson = (a: PersonSnapshot | null | undefined, b: PersonSnapshot | null | undefined) =>
  !!a && !!b && typeof a.id === "string" && a.id !== "" && a.id === b.id;

/** Both lines, in display order: accountable first, then what started it. When the
 *  same person asked for the work and started it, or is the declared person in both,
 *  say it once. */
export function attributionLines(startedBy: StartedBy | null | undefined, accountable: Accountable | null | undefined,
  subject: AttributionSubject = "task"): AttributionLine[] {
  // Only collapse when the starter is also declared (or demonstrably the same
  // person): a confirmed starter beside a declared accountable keeps its line.
  if (startedBy?.kind === "person" && startedBy.person && accountable?.source === "declared" && (startedBy.person.proof === "declared" || samePerson(startedBy.person, accountable.person))) {
    return [{ label: "Accountable", name: "This computer", detail: "not confirmed by a sign-in", short: "not confirmed by a sign-in" }];
  }
  if (startedBy?.kind === "person" && accountable?.person && samePerson(startedBy.person, accountable.person)) {
    if (accountable.source === "asked") {
      const proof = proofWords(accountable.person);
      const name = displayName(accountable.person);
      return [{ label: "Accountable", name,
        detail: `${askedWhy(subject)} and started it · ${proof}`,
        short: name ? `${proof} · ${askedWhy(subject)}` : `${noNameWords(accountable.person)} · ${askedWhy(subject)}` }];
    }
  }
  return [accountableLine(accountable, subject), startedByLine(startedBy)].filter((l): l is AttributionLine => l !== null);
}

/** What an agent generation is, in words: the known kinds by name, anything else just an agent. */
export function agentKindWords(kind: string | null | undefined): string {
  switch (kind) {
    case "coordinator": return "Coordinator";
    case "worker": return "Worker";
    case "reviewer": return "Reviewer";
    case "verifier": return "Verifier";
    default: return "Agent";
  }
}

/** Why an agent generation started, in reader words; an unknown cause claims nothing. */
export function generationCauseWords(cause: string | null | undefined): string {
  switch (cause) {
    case "spawn": return "started";
    case "relaunch": return "relaunched";
    case "recover": return "recovered";
    case "wake": return "woken";
    default: return "not known how it started";
  }
}

/** The attribution subject for a generation: a coordinator start has
 *  its own words (the owner is recorded at each launch, so a later
 *  owner is named, not the one at creation); every other agent's
 *  wording speaks of its task. */
export function generationSubject(kind: string | null | undefined): AttributionSubject {
  return kind === "coordinator" ? "coordinator" : "task";
}

/** Whether the task view shows anything: nothing when `accountable` is absent,
 *  not known, declared, or a person only declared, whatever started the work —
 *  unless `started_by` holds a person confirmed by a sign-in. An unknown source
 *  or proof with a person is shown. */
export function taskViewShows(startedBy: StartedBy | null | undefined, accountable: Accountable | null | undefined): boolean {
  if (accountable?.person && accountable.source && accountable.source !== "not_known" && accountable.source !== "declared"
    && accountable.person.proof !== "declared") return true;
  return startedBy?.kind === "person" && isConfirmedProof(startedBy.person);
}

/** Whether a start shows as a plain start in a start list: the person
 *  is only declared, not known, or missing (the entry the task view
 *  would hide). A plain start shows only when, why, the agent and the
 *  model: never a person, "This computer", or an accountable /
 *  started-by line. A person with a proof this version does not know
 *  is not plain: the start names them and says it is not known how
 *  they were confirmed. Decided by the entry alone, never by a guess
 *  about sign-in on this Quark. */
export function plainStart(startedBy: StartedBy | null | undefined, accountable: Accountable | null | undefined): boolean {
  return !taskViewShows(startedBy, accountable);
}
