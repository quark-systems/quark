// The list of a page's sections down its left side, as on Settings: an icon and a name each, with a
// count and a dot for "something here changed". The current one is selected; each is a link, so a
// section can be opened in place, bookmarked or linked to.
import React from "react";
import { Icon, IconName } from "./Icon";
import { cx } from "./cx";

export interface SectionNavItem {
  id: string;
  label: string;
  icon: IconName;
  href: string;
  /** Shown at the end of the row; leave out for none. */
  count?: number;
  /** A small accent dot before the count, e.g. a setting here differs from its default. */
  marked?: boolean;
  markLabel?: string;
}

export function SectionNav({ label, items, current, onPick, testid }: {
  label: string; items: SectionNavItem[]; current: string | null;
  /** Called on a plain click before the link is followed, e.g. to clear a search. */
  onPick?: (id: string) => void; testid?: string;
}) {
  return (
    <nav aria-label={label} className="flex flex-col gap-0.5" data-testid={testid}>
      {items.map((it) => {
        const on = it.id === current;
        return (
          <a key={it.id} href={it.href} aria-current={on ? "page" : undefined} onClick={() => onPick?.(it.id)}
            data-testid={testid ? `${testid}-${it.id}` : undefined}
            className={cx(
              "flex min-h-9 items-center gap-2.5 rounded-m px-2.5 py-1.5 font-sans text-control no-underline transition-colors",
              "focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent",
              on ? "bg-selection-strong text-fg" : "text-fg hover:bg-selection",
            )}>
            <span className={on ? "text-fg" : "text-dim"}><Icon name={it.icon} /></span>
            <span className="min-w-0 flex-1 truncate">{it.label}</span>
            {it.marked && <span className="size-1.5 shrink-0 rounded-full bg-accent" role="img" aria-label={it.markLabel ?? "Changed"} />}
            {it.count !== undefined && <span className="font-mono text-xs tabular-nums text-dim">{it.count}</span>}
          </a>
        );
      })}
    </nav>
  );
}
