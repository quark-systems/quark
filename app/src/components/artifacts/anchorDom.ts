// Finding comment anchors in a rendered artifact (a document, code or table in the app's own DOM):
// a Range over the quoted words, or the pinned element, and painting them with the CSS Custom
// Highlight API where the webview has it. Pages are framed on another origin; their picker script
// does the same inside the frame.
import type { CommentAnchor } from "../../api";
import { findAnchor } from "../../commentThreads";

/** The text nodes under `root`, with whitespace folded as `findAnchor` folds it, and where each
 *  folded character came from. */
function foldedText(root: Element): { text: string; at: { node: Text; offset: number }[] } {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  let text = "";
  const at: { node: Text; offset: number }[] = [];
  let space = false;
  for (let n = walker.nextNode() as Text | null; n; n = walker.nextNode() as Text | null) {
    const v = n.nodeValue ?? "";
    for (let i = 0; i < v.length; i++) {
      if (/\s/.test(v[i])) {
        if (space) continue;
        space = true;
        text += " ";
      } else {
        space = false;
        text += v[i];
      }
      at.push({ node: n, offset: i });
    }
  }
  return { text, at };
}

/** The pinned element, by its path from `root`. */
export function elementFor(root: Element, a: Pick<CommentAnchor, "element">): Element | null {
  if (!a.element) return null;
  try { return root.querySelector(`:scope > ${a.element}`); } catch { return null; }
}

/** A Range over an anchor's words inside `root`, or null when they are gone. */
export function rangeFor(root: Element, a: CommentAnchor): Range | null {
  const el = elementFor(root, a);
  if (el) {
    const r = document.createRange();
    r.selectNodeContents(el);
    return r;
  }
  const { text, at } = foldedText(root);
  const found = findAnchor(text, a);
  if (!found || found.length === 0) return null;
  const start = at[found.at], end = at[found.at + found.length - 1];
  if (!start || !end) return null;
  const r = document.createRange();
  r.setStart(start.node, start.offset);
  r.setEnd(end.node, end.offset + 1);
  return r;
}

/** Ranges over each of `texts` inside `root` (the words a change wrote). */
export function rangesOf(root: Element, texts: string[]): Range[] {
  return texts.map((t) => rangeFor(root, { quote: t })).filter((r): r is Range => !!r);
}

type HighlightCtor = new (...ranges: Range[]) => unknown;
interface Registry { set(name: string, h: unknown): void; delete(name: string): void }

/** Paints named groups of ranges; an empty group clears its paint. A no-op where the webview has
 *  no Highlight API. */
export function paint(groups: Record<string, Range[]>) {
  const reg = (globalThis.CSS as unknown as { highlights?: Registry } | undefined)?.highlights;
  const H = (globalThis as unknown as { Highlight?: HighlightCtor }).Highlight;
  if (!reg || !H) return;
  for (const [name, ranges] of Object.entries(groups)) {
    if (ranges.length) reg.set(name, new H(...ranges));
    else reg.delete(name);
  }
}

export const PAINT_GROUPS = ["qc-open", "qc-busy", "qc-changed", "qc-selected"] as const;
