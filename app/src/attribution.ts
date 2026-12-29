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

export type AttributionSubject = "task" | "project";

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

const askedWhy = (subject: AttributionSubject) => subject === "project" ? "asked for this Project" : "asked for this task";
const ownerWhy = (subject: AttributionSubject) =>
  subject === "project" ? "the Project's owner when this Project was created" : "the Project's owner when this task started";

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

const CAUSES: Record<string, string> = {
  Relaunch: "relaunched", Recover: "recovered", Wake: "woken",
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

/** Whether the task view shows anything: nothing when `accountable` is absent,
 *  not known, declared, or a person only declared, whatever started the work —
 *  unless `started_by` holds a person confirmed by a sign-in. An unknown source
 *  or proof with a person is shown. */
export function taskViewShows(startedBy: StartedBy | null | undefined, accountable: Accountable | null | undefined): boolean {
  if (accountable?.person && accountable.source && accountable.source !== "not_known" && accountable.source !== "declared"
    && accountable.person.proof !== "declared") return true;
  return startedBy?.kind === "person" && isConfirmedProof(startedBy.person);
}
