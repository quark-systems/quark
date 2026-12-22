// A split plan as the review screen shows it (quark#614): which team takes what, what waits across
// projects, and moving one item to another team.
import type { MoveCounts } from "./api";
import type { SplitItem, SplitLink, SplitPreview, SplitSpec, SplitTarget } from "./api/splits";

/** Where the program office's items are listed: no team takes them. */
export const OFFICE = "";

export interface SplitRow { key: string; name: string; counts: MoveCounts; target: SplitTarget | null }

/** The teams in the plan's order, then the project itself. */
export function splitRows(spec: SplitSpec, preview: SplitPreview, project: string): SplitRow[] {
  return [
    ...preview.targets.map((t, i) => ({ key: t.dir, name: t.name, counts: t.counts, target: spec.targets[i] ?? null })),
    { key: OFFICE, name: project, counts: preview.left_behind, target: null },
  ];
}

export const at = (i: SplitItem) => i.target ?? OFFICE;

const LIST = { issue: "issues", memory: "memories", artifact: "artifacts" } as const;

/** The items `key` takes: issues in work first, then open issues, memories, library files and closed issues. */
export function itemsOf(items: SplitItem[], key: string): SplitItem[] {
  const rank = (i: SplitItem) => (i.in_work ? 0 : i.kind === "issue" ? (i.closed ? 4 : 1) : i.kind === "memory" ? 2 : 3);
  return items.filter((i) => at(i) === key).sort((a, b) => rank(a) - rank(b));
}

/**
 * The plan with `item` in `to` (a team's key, or OFFICE to keep it here). A team that takes it by a
 * label takes its present issues by id instead of that label, since a label can't leave one out.
 */
export function reassign(spec: SplitSpec, preview: SplitPreview, item: SplitItem, to: string): SplitSpec {
  const list = LIST[item.kind];
  return {
    ...spec,
    targets: spec.targets.map((t, i) => {
      const key = preview.targets[i]?.dir;
      if (key !== to && key !== at(item)) return t;
      // Written out from the preview, so an artifact the plan names by slug is found too.
      const mine = preview.items.filter((x) => x.kind === item.kind && at(x) === key && x.id !== item.id).map((x) => x.id);
      if (key === to) mine.push(item.id);
      const next = { ...t, [list]: mine };
      if (key !== to && item.kind === "issue") next.labels = (t.labels ?? []).filter((l) => !item.labels?.includes(l));
      return next;
    }),
  };
}

export interface Wait { issue: SplitItem; on: SplitItem; from: string; to: string }

/** Open issues that will wait for an open issue in another project. */
export function waits(preview: SplitPreview): Wait[] {
  const issues = new Map(preview.items.filter((i) => i.kind === "issue").map((i) => [i.id, i]));
  return (preview.links ?? []).flatMap((l: SplitLink) => {
    const issue = issues.get(l.issue), on = issues.get(l.depends_on);
    return issue && on && !issue.closed && !on.closed && l.kind === "blocks"
      ? [{ issue, on, from: l.target, to: l.depends_on_target ?? OFFICE }] : [];
  });
}

export interface ProposedSplit { teams: string[]; issues: number; memories: number; files: number; blocked: number }

/** What the coordinator's `propose_split` answered: the teams and how much goes to them (crates/quarkd/src/split_brief.rs). */
export function parseProposed(text: string | null | undefined): ProposedSplit | null {
  if (!text?.startsWith("Split plan, revision ")) return null;
  const out: ProposedSplit = { teams: [], issues: 0, memories: 0, files: 0, blocked: 0 };
  const [head, rest = ""] = text.split("This Project becomes their program office");
  for (const m of head.matchAll(/^- (.+): (\d+) issues \(\d+ open\), (\d+) memories, (\d+) library files$/gm)) {
    out.teams.push(m[1]);
    out.issues += Number(m[2]); out.memories += Number(m[3]); out.files += Number(m[4]);
  }
  const block = /it cannot be applied yet:\n((?:- .*\n?)+)/.exec(rest);
  out.blocked = block ? block[1].trim().split("\n").length : 0;
  return out.teams.length ? out : null;
}

/** "Engine, Lake writes and Agent access". */
export function listed(names: string[]): string {
  return names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
