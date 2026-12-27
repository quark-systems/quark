// Ordering and lookups for the Memory screen, kept pure so they are easy to test.
import type { ArchivedMemory, BeadsMemory, CurationAction, CurationItem, MemoryArchiveReason, MemoryEntry, MemoryKind, MemoryProposal, UserMemoryEntry } from "./api";

/** A Project's proposals awaiting review, oldest first, like open decisions; workers' learnings
 * the coordinator has not vetted yet come after them, since they may still be filed or dropped. */
export function pendingProposals(all: MemoryProposal[], projectId: string): MemoryProposal[] {
  const rank = (m: MemoryProposal) => (m.state === "proposed" ? 0 : 1);
  return all.filter((m) => m.project_id === projectId && (m.state === "proposed" || m.state === "triage"))
    .sort((a, b) => rank(a) - rank(b) || a.proposed_at.localeCompare(b.proposed_at) || a.id.localeCompare(b.id));
}

/** Entries newest first; hand-written files, which carry no date, come last by path. */
export function sortEntries(entries: MemoryEntry[]): MemoryEntry[] {
  const when = (e: MemoryEntry) => e.accepted_at ?? e.date ?? "";
  return [...entries].sort((a, b) => when(b).localeCompare(when(a)) || a.path.localeCompare(b.path));
}

/** The user-level copy of a Project's entry, when it was promoted. */
export function promotedCopy(shared: UserMemoryEntry[], e: MemoryEntry): UserMemoryEntry | undefined {
  return shared.find((u) => u.project_id === e.project_id && u.entry_id === e.id);
}

/** `owner/repo#12` for a forge pull request URL; the URL itself when it has another shape. */
export function prLabel(url: string): string {
  const m = /^https?:\/\/[^/]+\/([^/]+\/[^/]+)\/pull\/(\d+)/.exec(url);
  return m ? `${m[1]}#${m[2]}` : url;
}

export const KIND_LABEL: Record<MemoryKind, string> = { rule: "Rule", fact: "How it works", gotcha: "Gotcha", snapshot: "Snapshot" };
export const REASON_LABEL: Record<MemoryArchiveReason, string> = {
  superseded: "Replaced", merged: "Merged", expired: "No longer true", moved_to_docs: "Moved to docs", forgotten: "Forgotten",
};

/** Every topic, the one with the most memories first: its place decides its colour everywhere. */
export function topicOrder(memories: BeadsMemory[], archive: ArchivedMemory[] = []): string[] {
  const n = new Map<string, number>();
  for (const t of [...memories.map((m) => m.details?.topic), ...archive.map((a) => a.topic)]) if (t) n.set(t, (n.get(t) ?? 0) + 1);
  return [...n].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([t]) => t);
}

export interface LineageStep { key: string; value: string; from: string; reason: MemoryArchiveReason | null }

/** What a memory took the place of, and what those had, oldest first, then the memory itself. */
export function lineage(m: BeadsMemory, archive: ArchivedMemory[]): LineageStep[] {
  const seen = new Set([m.key]), past: ArchivedMemory[] = [];
  for (let next = [m.key]; next.length;) {
    const found = archive.filter((a) => a.superseded_by && next.includes(a.superseded_by) && !seen.has(a.key));
    found.forEach((a) => seen.add(a.key));
    past.push(...found);
    next = found.map((a) => a.key);
  }
  return [
    ...past.sort((a, b) => a.valid_from.localeCompare(b.valid_from)).map((a) => ({ key: a.key, value: a.value, from: a.valid_from, reason: a.reason })),
    { key: m.key, value: m.value, from: m.details?.valid_from ?? m.accepted_at ?? "", reason: null },
  ];
}

export interface River { /** The first day of each step. */ steps: string[]; stepDays: number; bands: { topic: string | null; counts: number[] }[]; totals: number[] }

/** How many memories each stretch of time taught the Project, by topic, archived ones included.
 * Steps are days, or weeks once the memories span more than 60 days. Null without two days to show. */
export function river(memories: BeadsMemory[], archive: ArchivedMemory[]): River | null {
  const DAY = 864e5;
  const all = [
    ...memories.map((m) => ({ at: m.details?.valid_from ?? m.accepted_at, topic: m.details?.topic ?? null })),
    ...archive.map((a) => ({ at: a.valid_from, topic: a.topic })),
  ].map((x) => ({ ...x, day: Math.floor(Date.parse(x.at ?? "") / DAY) })).filter((x) => isFinite(x.day));
  if (!all.length) return null;
  const first = Math.min(...all.map((x) => x.day)), last = Math.max(...all.map((x) => x.day));
  if (first === last) return null;
  const stepDays = last - first > 60 ? 7 : 1, n = Math.floor((last - first) / stepDays) + 1;
  const topics: (string | null)[] = [...topicOrder(memories, archive)];
  if (all.some((x) => !x.topic)) topics.push(null);
  const bands = topics.map((topic) => ({ topic, counts: new Array<number>(n).fill(0) }));
  for (const x of all) bands[topics.indexOf(x.topic || null)].counts[Math.floor((x.day - first) / stepDays)]++;
  return {
    stepDays, bands,
    steps: Array.from({ length: n }, (_, i) => new Date((first + i * stepDays) * DAY).toISOString().slice(0, 10)),
    totals: Array.from({ length: n }, (_, i) => bands.reduce((sum, b) => sum + b.counts[i], 0)),
  };
}

/** The order the curator's proposals are shown in: what changes the most first. */
const ACTIONS: CurationAction[] = ["charter", "supersede", "merge", "expire", "graduate", "verify"];

/** What waits for the user, one group for each kind of change. */
export function curationGroups(items: CurationItem[]): { action: CurationAction; items: CurationItem[] }[] {
  const open = items.filter((i) => i.state === "proposed");
  return ACTIONS.map((action) => ({ action, items: open.filter((i) => i.action === action) })).filter((g) => g.items.length);
}
