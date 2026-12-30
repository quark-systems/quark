// Finds text that runs out of its box: the check behind the long-text rules in
// docs/design-system/README.md ("Long text"). On the current page it flags:
// - spill: a box with a visible edge (border or background) whose content is wider or taller than
//   the box and is not scrolled or clipped, so text runs over the edge or onto its neighbours;
// - cut: text that a box hides part of with no ellipsis or line clamp, so words stop mid-letter;
// - overlap: two neighbouring parts of a row drawn over each other.
// Scrolling boxes (overflow auto or scroll) are fine: everything in them can be reached.
import type { Page } from "@playwright/test";

export interface Overflow { kind: "spill" | "cut" | "overlap"; where: string; text: string; by: number }

export async function findOverflows(page: Page, root = "body"): Promise<Overflow[]> {
  return page.evaluate((root) => {
    const out: { kind: "spill" | "cut" | "overlap"; where: string; text: string; by: number }[] = [];
    const transparent = (c: string) => c === "transparent" || /rgba\([^)]*,\s*0\)$/.test(c);
    const describe = (el: Element) => {
      const parts: string[] = [];
      for (let e: Element | null = el; e && parts.length < 3 && e !== document.body; e = e.parentElement) {
        const id = e.getAttribute("data-testid");
        const cls = typeof e.className === "string" ? e.className.split(/\s+/).filter((c) => c && !/[:[\]/]/.test(c)).slice(0, 3).join(".") : "";
        parts.unshift(e.tagName.toLowerCase() + (id ? `[data-testid=${id}]` : "") + (cls ? "." + cls : ""));
      }
      return parts.join(" > ");
    };
    const snippet = (el: Element) => (el.textContent ?? "").trim().replace(/\s+/g, " ").slice(0, 80);
    const skip = (el: Element) => !!el.closest("svg, .xterm, pre, textarea, input, select, .sr-only, .ui-sr, [data-overflow-ok]");
    const scrolls = (s: CSSStyleDeclaration) => /auto|scroll/.test(s.overflowX + s.overflowY);
    const scope = document.querySelector(root);
    if (!scope) return out;
    const seen = new Set<Element>();
    for (const el of scope.querySelectorAll<HTMLElement>("*")) {
      if (skip(el)) continue;
      const r = el.getBoundingClientRect();
      if (r.width <= 1 || r.height <= 1) continue;
      const s = getComputedStyle(el);
      if (s.display === "inline" || s.display === "contents" || s.visibility === "hidden") continue;
      const text = snippet(el);
      if (!text) continue;

      // Spill: an edged box whose content is bigger than it, with nothing clipping or scrolling it.
      const edge = (parseFloat(s.borderRightWidth) > 0 && !transparent(s.borderRightColor)) || !transparent(s.backgroundColor);
      if (edge && s.overflowX === "visible" && el.scrollWidth - el.clientWidth > 1) {
        out.push({ kind: "spill", where: describe(el), text, by: el.scrollWidth - el.clientWidth });
      } else if (edge && s.overflowY === "visible" && el.scrollHeight - el.clientHeight > 2) {
        out.push({ kind: "spill", where: describe(el), text, by: el.scrollHeight - el.clientHeight });
      }

      // Overlap: two in-flow children of a flex row whose boxes cross.
      if (/flex/.test(s.display) && s.flexDirection.startsWith("row")) {
        const kids = [...el.children].filter((k) => {
          const ks = getComputedStyle(k);
          return ks.position === "static" && ks.display !== "none" && (k.textContent ?? "").trim() && !skip(k);
        }).map((k) => [k, k.getBoundingClientRect()] as const).filter(([, b]) => b.width > 1 && b.height > 1);
        for (let i = 1; i < kids.length; i++) {
          const [prevEl, a] = kids[i - 1], [k, b] = kids[i];
          const x = Math.min(a.right, b.right) - Math.max(a.left, b.left), y = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
          if (x > 1 && y > 1) { out.push({ kind: "overlap", where: describe(k), text: snippet(k), by: Math.round(x) }); continue; }
          // A shrunk flex item's box can stop short while its own text, with
          // nothing clipping it, paints on over the next item (the harness
          // chip over the pull-request pill). The box check above sees no
          // crossing; the text itself does.
          const own = [...prevEl.childNodes].filter((n) => n.nodeType === 3 && n.textContent!.trim());
          if (!own.length || getComputedStyle(prevEl).overflowX !== "visible" || y <= 1) continue;
          const range = document.createRange();
          range.setStartBefore(own[0]); range.setEndAfter(own[own.length - 1]);
          const t = range.getBoundingClientRect();
          if (t.right > b.left + 1 && Math.min(t.bottom, b.bottom) - Math.max(t.top, b.top) > 1) {
            out.push({ kind: "overlap", where: describe(prevEl), text: snippet(prevEl), by: Math.round(t.right - b.left) });
          }
        }
      }

      // Cut: this element's own text reaches past a box that hides it, before any scroller.
      const own = [...el.childNodes].filter((n) => n.nodeType === 3 && n.textContent!.trim());
      if (!own.length) continue;
      const range = document.createRange();
      range.setStartBefore(own[0]); range.setEndAfter(own[own.length - 1]);
      const t = range.getBoundingClientRect();
      // Its own text is wider than it: drawn over whatever sits beside it.
      if (s.overflowX === "visible" && t.right - r.right > 1) {
        out.push({ kind: "spill", where: describe(el), text, by: Math.round(t.right - r.right) });
        continue;
      }
      for (let a: HTMLElement | null = el; a && a !== document.body; a = a.parentElement) {
        const as = getComputedStyle(a);
        if (scrolls(as)) break;
        if (as.overflowX === "visible" && as.overflowY === "visible") continue;
        const ar = a.getBoundingClientRect();
        const past = Math.max(t.right - ar.right, ar.left - t.left, as.overflowY === "visible" ? 0 : t.bottom - ar.bottom);
        if (past <= 1) continue;
        // An ellipsis or a line clamp on the box that holds the text marks the cut as intended.
        const marked = (as.textOverflow === "ellipsis" && (a === el || a === el.parentElement)) || as.webkitLineClamp !== "none"
          || getComputedStyle(el).webkitLineClamp !== "none";
        if (!marked && !seen.has(a)) { seen.add(a); out.push({ kind: "cut", where: describe(el), text, by: Math.round(past) }); }
        break;
      }
    }
    return out;
  }, root);
}
