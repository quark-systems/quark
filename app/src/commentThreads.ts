// Comment threads on artifacts, kept pure so they are easy to test: a thread's state as a pill,
// which threads show and in what order, finding an anchor's words in the rendered text, and
// laying cards out in the margin level with their spots without overlapping. The screen is
// `components/artifacts/CommentMargin.tsx`.
import type { ArtifactComment, CommentAnchor } from "./api";
import type { PillState } from "./ui/StatePill";

/** Whether Quark answers it (a comment thread) rather than it being sent by hand. */
export const isThread = (c: Pick<ArtifactComment, "chat_id">) => !!c.chat_id;

/** Whether Quark is on it now. */
export const isRunning = (c: Pick<ArtifactComment, "state">) => c.state === "working" || c.state === "queued";

/** A thread's state as a StatePill shows it: one word, with the version its change made. */
export function threadPill(c: Pick<ArtifactComment, "state" | "edit_version">): { state: PillState; label: string } {
  switch (c.state) {
    case "working": return { state: "busy", label: "Working" };
    case "queued": return { state: "queued", label: "Queued" };
    case "done": return { state: "done", label: c.edit_version ? `Done · v${c.edit_version}` : "Answered" };
    case "needs_you": return { state: "needs", label: "Needs you" };
    case "failed": return { state: "failed", label: "Failed" };
    case "resolved": return { state: "done", label: "Resolved" };
    case "sent": return { state: "queued", label: "Sent" };
    case "open": return { state: "idle", label: "Not sent" };
  }
}

/** What the anchor is: selected words, a pinned element, or the whole artifact. */
export function anchorKind(a: CommentAnchor | null | undefined): "Words" | "Element" | "Whole artifact" {
  return !a?.quote ? "Whole artifact" : a.element ? "Element" : "Words";
}

/** Numbers threads 1, 2, 3… in the order they were written, so a number never changes. */
export function numberThreads(list: ArtifactComment[]): Map<string, number> {
  const byAge = [...list].sort((x, y) => x.created_at.localeCompare(y.created_at) || x.id.localeCompare(y.id));
  return new Map(byAge.map((c, i) => [c.id, i + 1]));
}

/** Open threads, and resolved ones folded apart. */
export function splitThreads(list: ArtifactComment[]): { open: ArtifactComment[]; resolved: ArtifactComment[] } {
  return { open: list.filter((c) => c.state !== "resolved"), resolved: list.filter((c) => c.state === "resolved") };
}

/** Where an anchor's quote is in `text` (whitespace folded), using as much of its context as still
 *  matches; -1 when the words are gone (the thread is outdated). */
export function findAnchor(text: string, a: Pick<CommentAnchor, "quote" | "prefix" | "suffix">): { at: number; length: number } | null {
  const fold = (s: string) => s.replace(/\s+/g, " ");
  const q = fold(a.quote ?? "").trim();
  if (!q) return null;
  const flat = fold(text);
  const pre = fold(a.prefix ?? ""), suf = fold(a.suffix ?? "");
  for (const [p, s] of [[pre, suf], [pre, ""], ["", suf], ["", ""]] as const) {
    const i = flat.indexOf(p + q + s);
    if (i >= 0) return { at: i + p.length, length: q.length };
  }
  return null;
}

/** Margin cards' tops: each as near its spot as it can be, sliding down so none overlap. Cards
 *  without a spot (`want` null) follow the last placed one. */
export function layoutMargin(items: { id: string; want: number | null; height: number }[], gap = 8): Map<string, number> {
  const placed = new Map<string, number>();
  let floor = 0;
  const order = [...items].sort((x, y) => (x.want ?? Infinity) - (y.want ?? Infinity));
  for (const it of order) {
    const top = Math.max(it.want ?? floor, floor);
    placed.set(it.id, top);
    floor = top + it.height + gap;
  }
  return placed;
}

/** The text a thread's latest change wrote, for marking what changed in the artifact. */
export function changedText(c: Pick<ArtifactComment, "edits">): string[] {
  return (c.edits ?? []).map((e) => e.replace.replace(/\s+/g, " ").trim()).filter((t) => t.length > 0 && t.length <= 400);
}

/** A path for `el` from `root`, as tag:nth-of-type steps, so a pin is found again. */
export function elementPath(el: Element, root: Element): string {
  const parts: string[] = [];
  let node: Element | null = el;
  while (node && node !== root) {
    let n = 1;
    for (let s = node.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === node.tagName) n++;
    parts.unshift(`${node.tagName.toLowerCase()}:nth-of-type(${n})`);
    node = node.parentElement;
  }
  return parts.join(" > ");
}
