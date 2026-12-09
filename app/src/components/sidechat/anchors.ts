// Where a side chat's anchor and an answer's sources open, and how they read in a line.
import type { SideChatAnchor, SideChatSource } from "../../api";
import { href } from "../../nav";

const KIND_WORD: Record<string, string> = {
  decision: "decision", issue: "issue", worker: "worker", "pull-request": "pull request", artifact: "artifact",
};

export function anchorLabel(a: SideChatAnchor): string {
  return a.title ? `${KIND_WORD[a.kind] ?? a.kind}: ${a.title}` : `${KIND_WORD[a.kind] ?? a.kind} ${a.id}`;
}

/** Where an object of `kind` with `id` opens in project `pid`, if it is one of Quark's own. */
export function objectHref(pid: string, kind: string, id: string): string | undefined {
  switch (kind) {
    case "decision": return href({ name: "decisions", project: pid, id });
    case "issue": return href({ name: "issues", project: pid, id });
    case "worker": return href({ name: "task", id });
    case "pull-request": return href({ name: "pulls", project: pid, id });
    case "artifact": return href({ name: "artifact", project: pid, slug: id });
    default: return undefined;
  }
}

export function anchorHref(pid: string, a: SideChatAnchor): string {
  return objectHref(pid, a.kind, a.id) ?? href({ name: "project", id: pid });
}

/** A source's link: Quark's own objects open in the app, web sources at their URL. */
export function sourceHref(pid: string, s: SideChatSource): string | undefined {
  if (!s.id) return undefined;
  if (s.kind === "web" && /^https?:\/\//.test(s.id)) return s.id;
  return objectHref(pid, s.kind, s.id);
}
