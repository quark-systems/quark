// Plain words for audit entries. Pure, so every action, kind, result and
// proof in docs/engine/audit-log.md is unit-tested. Wording: "Accountable",
// "This computer", "confirmed by sign-in", "not confirmed by a sign-in",
// "Not known". A person here is issuer/subject/name/email/proof/proven.
// Unknown actions, kinds, proofs or results are shown as stored, never guessed.
import type { AuditActor, AuditAccountable, AuditEntry, AuditPerson, AuditPrune } from "./api/audit";

const CONFIRMED_PROOFS = ["quark_cloud", "oidc", "gateway"];

/** Whether this person was confirmed by a sign-in. `proven: false` always wins. */
export function isConfirmed(p: AuditPerson | null | undefined): boolean {
  if (!p) return false;
  if (p.proven === false) return false;
  return CONFIRMED_PROOFS.includes(p.proof ?? "");
}

/** How a person was confirmed, in plain words. The one proof wording. */
function proofText(p: AuditPerson | null | undefined): string {
  if (!p) return "Not known how the person was confirmed";
  if (p.proven && CONFIRMED_PROOFS.includes(p.proof ?? "")) return "confirmed by sign-in";
  if (p.proven === false || p.proof === "declared") return "not confirmed by a sign-in";
  return "Not known how the person was confirmed";
}

/** How a person was confirmed, on a second line: a mark plus words, never
 * colour alone. */
export function proofLine(p: AuditPerson | null | undefined): string {
  const text = proofText(p);
  return text.startsWith("confirmed") ? `✓ ${text}` : text.startsWith("not") ? `✕ ${text}` : `? ${text}`;
}

/** The person's display name, or null when there is none. */
export function personName(p: AuditPerson | null | undefined): string | null {
  const n = p?.name?.trim();
  return n ? n : null;
}

/**
 * Name first, then email when there is no name. A declared person with no
 * name is "This computer"; a person with no name and no email is said so
 * plainly. Never shows a sign-in id here — ids live only in entry details.
 */
export function personDisplay(p: AuditPerson | null | undefined): string {
  if (!p) return "Not known";
  const name = personName(p);
  if (name) return name;
  const email = p.email?.trim();
  if (email) return email;
  // Only a declared person is "This computer"; proven:false also covers a
  // person with no recorded proof, who is still a person.
  if (p.proof === "declared") return "This computer";
  return "A person, name not known";
}

/**
 * Display for the list: a declared person is "This computer", so
 * the name sent is not shown as a person. Details use personDisplay, which
 * shows the name as not checked.
 */
export function listPersonDisplay(p: AuditPerson | null | undefined): string {
  if (p?.proof === "declared") return "This computer";
  return personDisplay(p);
}

/** A person line: display name, then the proof wording. */
export function personLine(p: AuditPerson | null | undefined): string {
  if (!p) return "Not known";
  return `${personDisplay(p)} · ${proofText(p)}`;
}

export const ACTOR_KIND_WORDS: Record<string, string> = {
  person: "A person",
  device: "A device",
  coordinator: "The coordinator",
  worker: "A worker",
  automatic_rule: "An automatic rule",
  issue_tracker: "An issue tracker",
  quark: "Quark",
  unknown: "Not known",
};

/** What the actor is, in words; an unknown kind is shown as stored. */
export function actorKindWords(kind: string | undefined): string {
  if (!kind) return "Not known";
  return ACTOR_KIND_WORDS[kind] ?? kind;
}

/**
 * The actor in words. A device keeps its device id only in details; here it
 * is just "a device". An unconfirmed person is never shown as confirmed,
 * whatever name is sent.
 */
export function actorWords(a: AuditActor | null | undefined): string {
  if (!a) return "Not known";
  if (a.kind === "device") return "A device";
  if (a.kind && a.kind !== "person" && ACTOR_KIND_WORDS[a.kind]) return ACTOR_KIND_WORDS[a.kind];
  return personLine(a);
}

export const ACCOUNTABLE_SOURCE_WORDS: Record<string, string> = {
  asked: "asked for this",
  owner: "the Project's owner",
  declared: "nobody signs in on this Quark",
  not_known: "Not known",
  not_recorded: "Not recorded",
};

/** Why a person is accountable, in words; an unknown source is shown as stored. */
export function accountableSourceWords(source: string): string {
  return ACCOUNTABLE_SOURCE_WORDS[source] ?? source;
}

/** The accountable person in words, with why they are accountable. */
export function accountableWords(a: AuditAccountable | null | undefined): string {
  if (!a) return "Not known";
  if (a.source === "not_known" || a.source === "not_recorded") return "Not known";
  const why = ACCOUNTABLE_SOURCE_WORDS[a.source];
  if (!personName(a) && !a.email?.trim() && !a.proof && !a.issuer && !a.subject) return "Not known";
  const person = personLine(a);
  return why ? `${person} · ${why}` : person;
}

const RESULT_WORDS: Record<string, string> = {
  done: "Done",
  failed: "Failed",
  refused: "Refused",
  requested: "Requested",
};

/** A result in plain words; an unknown result is shown as stored. */
export function resultWords(result: string): string {
  return RESULT_WORDS[result] ?? result;
}

const DOMAIN_WORDS: Record<string, string> = {
  secret: "secret",
  credential: "credential",
  account_key: "account key",
  account_host_token: "account host token",
  classifier_key: "classifier key",
  web_search: "web search",
  auth: "sign-in",
  agent: "agent",
  decision: "decision",
  approval: "approval",
  pr: "pull request",
  owner: "owner",
  project: "Project",
  audit_log: "audit log",
};

const VERB_WORDS: Record<string, string> = {
  create: "created",
  replace: "replaced",
  change: "changed",
  change_hosts: "changed the hosts of",
  set: "set",
  delete: "deleted",
  sign_in: "signed in",
  refuse: "refused a sign-in",
  start: "started",
  stop: "stopped",
  answer: "answered",
  give: "gave",
  merge: "merged",
  change_retention: "changed how long entries are kept",
};

/**
 * An action in plain words, e.g. `secret.delete` → "deleted a secret",
 * `auth.sign_in` → "signed in", `audit_log.change_retention` → "changed
 * how long entries are kept". Unknown actions are shown as stored.
 */
export function actionWords(action: string): string {
  const dot = action.indexOf(".");
  if (dot < 0) return action;
  const domain = DOMAIN_WORDS[action.slice(0, dot)];
  const verb = VERB_WORDS[action.slice(dot + 1)];
  if (!domain || !verb) return action;
  // Known actions start with a capital, like other lists; an action this
  // version does not know is shown exactly as stored.
  const known = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);
  if (action === "auth.sign_in") return known("signed in");
  if (action === "auth.refuse") return known("refused a sign-in");
  if (action === "audit_log.change_retention") return known("changed how long entries are kept");
  if (action === "owner.change") return known("changed the Project's owner");
  if (action === "project.delete") return known("deleted a Project");
  return known(`${verb} ${/^[aeiou]/.test(domain) ? "an" : "a"} ${domain}`);
}

const TARGET_KIND_WORDS: Record<string, string> = {
  project: "Project",
  oidc: "sign-in",
  quark_cloud: "sign-in",
  gateway: "sign-in",
  device: "device",
  auth_attempt: "sign-in attempt",
  secret: "secret",
  project_secret: "Project secret",
  credential: "credential",
  project_credential: "Project credential",
  account_key: "account key",
  account_host_token: "account host token",
  classifier_key: "classifier key",
  audit_log: "audit log",
  agent: "agent",
  decision: "decision",
  approval: "approval",
  pr: "pull request",
};

/** A target kind in plain words; an unknown kind is shown as stored. */
export function targetKindWords(kind: string): string {
  return TARGET_KIND_WORDS[kind] ?? kind;
}

/** The target in words: known name when the app has one, else the stored id, marked as an id. */
export function targetWords(e: AuditEntry, nameFor?: (kind: string, id: string) => string | null | undefined): string {
  // A sign-in's own id stays in details; the list and chips say only what it is.
  if (["oidc", "quark_cloud", "gateway"].includes(e.target_kind)) return "sign-in";
  // The days live in What; the stored retention:old->new value stays in details.
  if (e.target_kind === "audit_log") return "audit log";
  if (e.target_kind === "device") return "device";
  const name = nameFor?.(e.target_kind, e.target_id);
  if (name) return name;
  // A known kind makes the stored id plain enough; an unknown kind marks it.
  return e.target_kind in TARGET_KIND_WORDS
    ? `${targetKindWords(e.target_kind)} ${e.target_id}`
    : `${e.target_kind} ${e.target_id} (id)`;
}

/**
 * The "what" for an entry, with the before/after days for a retention
 * change: `retention:365->90` → "Changed how long entries are kept: 365 days to 90 days".
 */
export function entryWhatWords(e: AuditEntry): string {
  if (e.action === "audit_log.change_retention") {
    const m = /^retention:([^->]+)->([^->]+)$/.exec(e.target_id);
    if (m) return `Changed how long entries are kept: ${retentionShort(m[1])} to ${retentionShort(m[2])}`;
  }
  if (e.action.startsWith("web_search.")) return webSearchWhatWords(e.action, e.target_id);
  return actionWords(e.action);
}

const WEB_SEARCH_PROVIDER_NAMES: Record<string, string> = { tavily: "Tavily", exa: "Exa" };
/** A provider id as a person reads it: the known names, an unknown id as it comes. */
const providerName = (id: string) => WEB_SEARCH_PROVIDER_NAMES[id] ?? id;

/** Web-search actions in words. The provider (or from/to) rides in the target id,
 *  as `tavily`, `tavily->exa`, `none->tavily` or `500->1000`; anything else stays a general word. */
export function webSearchWhatWords(action: string, targetId: string): string {
  const change = /^([^->]+)->([^->]+)$/.exec(targetId ?? "");
  const single = /^[a-z][a-z0-9_-]*$/i.test(targetId ?? "");
  switch (action) {
    case "web_search.key_saved": return single ? `Saved a key for ${providerName(targetId)}` : "Saved a web search key";
    case "web_search.key_replaced": return single ? `Replaced the key for ${providerName(targetId)}` : "Replaced a web search key";
    case "web_search.key_removed": return single ? `Removed the key for ${providerName(targetId)}` : "Removed a web search key";
    case "web_search.enabled": return "Turned on web search for OpenCode workers";
    case "web_search.disabled": return "Turned off web search for OpenCode workers";
    case "web_search.retried": return single ? `Tried ${providerName(targetId)} again` : "Tried web search again";
    case "web_search.provider_changed":
      if (!change) return "Changed the web search provider";
      if (change[1] === "none") return `Selected ${providerName(change[2])} for web search`;
      return `Changed the web search provider from ${providerName(change[1])} to ${providerName(change[2])}`;
    case "web_search.daily_limit_changed":
      return change && /^\d+$/.test(change[1]) && /^\d+$/.test(change[2])
        ? `Changed the web search daily limit from ${change[1]} to ${change[2]}` : "Changed the web search daily limit";
    default: return "Changed web search";
  }
}

/** "365 days", "1 day", or "keep everything" — for from/to phrasing. */
export function retentionShort(v: string | number | null | undefined): string {
  if (v == null || v === "keep_all") return "keep everything";
  const n = Number(v);
  return Number.isInteger(n) ? (n === 1 ? "1 day" : `${n} days`) : String(v);
}

/** How many refused attempts an entry stands for, in words. */
export function countWords(count: number | null | undefined): string | null {
  if (count == null || count <= 1) return null;
  return `${count} attempts`;
}

/** A local time on one line, with the exact UTC instant for hover. */
export function timeWords(ts: string): { text: string; title: string } {
  const d = new Date(ts);
  if (!isFinite(d.getTime())) return { text: ts, title: ts };
  return {
    text: d.toLocaleString(undefined, { month: "short", day: "numeric", year: "numeric", hour: "numeric", minute: "2-digit" }),
    title: d.toISOString(),
  };
}

/** The quiet line under the title: how long entries are kept. */
export function retentionWords(days: number | null): string {
  if (days == null) return "All entries are kept";
  return days === 1 ? "Entries are kept for 1 day" : `Entries are kept for ${days} days`;
}

/** Whether a retention value may be saved: null (keep everything) or 30–3650 whole days. */
export function isValidRetention(v: unknown): v is number | null {
  if (v === null) return true;
  return typeof v === "number" && Number.isInteger(v) && v >= 30 && v <= 3650;
}

/** The date from which entries go when retention is shortened to `days`. */
export function retentionCutoff(days: number, from: Date = new Date()): Date {
  const d = new Date(from);
  d.setDate(d.getDate() - days);
  return d;
}

/** The deleted-by-age note for the end of a list, or null when there is none to show. */
export function prunedNote(pruned: AuditPrune | null | undefined): string | null {
  if (!pruned) return null;
  const when = timeWords(pruned.latest_deleted_ts).text;
  return `Entries up to ${when} were deleted by age (${pruned.total_deleted} in all).`;
}

/** A hole above `pruned.max_deleted_seq`, between the entries at `index` and `index + 1`,
 * or at the start of the log (`index: -1`, before the first entry). */
export interface MissingEntryNote {
  /** Index of the entry the note follows in the displayed list, or -1 for the start. */
  index: number;
  /** How many entry numbers above `max_deleted_seq` are missing there. */
  count: number;
  text: string;
}

/** Which end of the log the shown entries reach, as loaded. */
export interface MissingStart {
  /** The order the shown entries came from, not the select's current value. */
  order: "newest" | "oldest";
  /** Whether more pages are still to load beyond the shown entries. */
  hasMore: boolean;
}

function missingEntryText(count: number): string {
  return count === 1
    ? "1 entry is missing here. It was not deleted by age."
    : `${count} entries are missing here. They were not deleted by age.`;
}

/**
 * Holes in `seq` between neighbouring entries of an unfiltered list.
 * A hole at or below `pruned.max_deleted_seq` may be deletion by age, so
 * only numbers above it are counted. `pruned: null` means deletion by
 * age never removed anything, so every hole counts in full; only an
 * absent `pruned` field (undefined) says nothing. Also nothing when any
 * filter narrows the list (a filtered list has holes anyway), a `seq`
 * is missing or not a whole number, or the numbers are not in one
 * strict order: say less rather than something wrong.
 *
 * With `start`, a hole before the oldest loaded number is also told,
 * as numbers begin at 1: `oldest - 1 - max_deleted_seq`, never expecting
 * the oldest entry to be `max_deleted_seq + 1` (deletion goes by date,
 * so the oldest left can sit below the mark, and then nothing shows).
 * Newest first that needs every page loaded; oldest first the first
 * page already holds the oldest entry. A single entry can still carry
 * a start hole; an empty list shows nothing.
 */
export function missingEntryNotes(
  entries: readonly { seq?: number | null }[] | null | undefined,
  pruned: AuditPrune | null | undefined,
  filtered: boolean,
  start?: MissingStart,
): MissingEntryNote[] {
  if (filtered || pruned === undefined || !entries || entries.length === 0) return [];
  const maxDeleted = pruned === null ? 0 : pruned.max_deleted_seq;
  if (!Number.isInteger(maxDeleted)) return [];
  const seqs: number[] = [];
  for (const e of entries) {
    if (!e || !Number.isInteger(e.seq)) return [];
    seqs.push(e.seq!);
  }
  const descending = seqs.every((s, i) => i === 0 || s < seqs[i - 1]);
  const ascending = seqs.every((s, i) => i === 0 || s > seqs[i - 1]);
  if (!descending && !ascending) return [];
  if (start && seqs.length > 1 && (start.order === "newest") !== descending) return []; // One entry fits either order.
  const notes: MissingEntryNote[] = [];
  if (start && (start.order === "oldest" || !start.hasMore)) {
    const count = Math.max(0, Math.min(...seqs) - 1 - maxDeleted);
    if (count > 0) {
      notes.push({ index: start.order === "oldest" ? -1 : seqs.length - 1, count, text: missingEntryText(count) });
    }
  }
  for (let i = 0; i < seqs.length - 1; i++) {
    const lower = Math.min(seqs[i], seqs[i + 1]);
    const higher = Math.max(seqs[i], seqs[i + 1]);
    // Numbers strictly between the neighbours, above max_deleted_seq.
    const count = Math.max(0, higher - 1 - Math.max(maxDeleted, lower));
    if (count > 0) notes.push({ index: i, count, text: missingEntryText(count) });
  }
  return notes;
}
