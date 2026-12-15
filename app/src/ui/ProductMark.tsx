// The design system's ProductMark, for Quark (docs/brand, docs/design-system/components/ProductMark): a cell with one corner cut open, two units at work and a third in
// the opening. Below 24 it is the small drawing, as the brand rules ask. In Quark blue by default;
// `plain` takes the colour of the text around it, for a filled button.
import React from "react";
import { cx } from "./cx";

export function ProductMark({ size = 20, name, plain, label, className }: {
  size?: number;
  /** The name beside the mark: "Quark Cloud" in the console, "Quark" in the app. */
  name?: string;
  /** Inherit the text colour, where blue on the background would not read (a primary button). */
  plain?: boolean;
  /** Names the mark when no word stands beside it. Left out, the drawing is decoration. */
  label?: string;
  className?: string;
}) {
  const drawing = (
    <svg width={size} height={size} viewBox="0 0 100 100" role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true}
      className={cx("flex-none", !plain && "text-accent", !name && className)} data-testid="brand-mark">
      {size < 24 ? (
        <>
          <path d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" strokeWidth="15" strokeLinejoin="round" />
          <circle cx="40" cy="60" r="11" fill="currentColor" /><circle cx="80" cy="20" r="13" fill="currentColor" />
        </>
      ) : (
        <>
          <path d="M62 14 H38 Q14 14 14 38 V62 Q14 86 38 86 H62 Q86 86 86 62 V38" fill="none" stroke="currentColor" strokeWidth="11" strokeLinejoin="round" />
          <circle cx="36" cy="64" r="7" fill="currentColor" /><circle cx="54" cy="46" r="7" fill="currentColor" /><circle cx="80" cy="20" r="10" fill="currentColor" />
        </>
      )}
    </svg>
  );
  if (!name) return drawing;
  return <span className={cx("inline-flex min-w-0 items-center gap-[9px] font-sans text-[14px] leading-none font-semibold text-fg", className)}>{drawing}<span className="truncate">{name}</span></span>;
}
