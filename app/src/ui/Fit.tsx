// Unbounded text in a bounded box: the long-text rules in docs/design-system/README.md.
// - Names and labels on one line (chips, tabs, row titles, headers, buttons) truncate with an ellipsis.
// - Previews (a card's summary, a row's question) clamp to a few lines.
// - Either way the full text shows on hover once it is cut, and stays in the DOM for screen readers.
// Every Fit is `min-w-0`, so it can shrink inside a flex row instead of pushing past its parent,
// and breaks unbroken paths and URLs anywhere rather than letting them run over the edge.
import React from "react";
import { cx } from "./cx";

/** Sets the element's tooltip to its full text while the text is cut, and clears it when it fits. */
export function showFullTextWhenCut(e: React.SyntheticEvent<HTMLElement>) {
  const el = e.currentTarget;
  if (el.dataset.fitTitle === "fixed") return;
  // The element itself, or a truncating part inside it (a button's label).
  const cut = [el, ...el.querySelectorAll<HTMLElement>(".truncate, [class*=line-clamp]")]
    .some((x) => x.scrollWidth > x.clientWidth + 1 || x.scrollHeight > x.clientHeight + 1);
  const text = (el.textContent ?? "").replace(/\s+/g, " ").trim();
  if (cut && text) el.title = text;
  else el.removeAttribute("title");
}

export function Fit({ lines = 1, as: Tag = "span", title, className, children, testid, ...rest }: {
  /** 1 truncates on one line; 2 or more clamps to that many lines. */
  lines?: number;
  as?: "span" | "div" | "h1" | "h2" | "h3" | "p" | "strong";
  /** A fixed tooltip; without it the full text shows on hover only when it is cut. */
  title?: string;
  className?: string;
  children: React.ReactNode;
  testid?: string;
} & Omit<React.HTMLAttributes<HTMLElement>, "title" | "className" | "children">) {
  const T = Tag as "span";
  return (
    <T {...rest} data-testid={testid} title={title} data-fit-title={title ? "fixed" : undefined}
      onMouseEnter={title ? undefined : showFullTextWhenCut}
      className={cx("min-w-0 wrap-anywhere", lines === 1 ? "truncate" : CLAMP[lines] ?? "line-clamp-3", className)}>
      {children}
    </T>
  );
}

const CLAMP: Record<number, string> = { 2: "line-clamp-2", 3: "line-clamp-3", 4: "line-clamp-4", 5: "line-clamp-5" };
