// A panel that slides over the right edge of the page with the detail of one row: a project, a
// person, a runtime. The list stays behind it. Escape, the close button or a click outside closes
// it and focus returns to the row. For a question that must be answered, use Dialog.
import { cx } from "./cx";
import React, { useRef } from "react";
import { Dialog as RDialog } from "radix-ui";
import { Icon } from "./Icon";
import { useLostEscape } from "./useLostEscape";

export function Drawer({ open, onOpenChange, title, kicker, children, footer, width = 440, testid, noCapture }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** What the drawer is about: the row's name. */
  title: string;
  /** The kind of thing, in small capitals above the title: "Project". */
  kicker?: string;
  children: React.ReactNode;
  /** Actions that stay at the bottom, such as a removal. */
  footer?: React.ReactNode;
  width?: number;
  testid?: string;
  /** Keep this subtree out of usage analytics (ph-no-capture). Portals render outside the page, so each needs its own mark. */
  noCapture?: boolean;
}) {
  // Radix returns focus only to its own Trigger; this drawer is opened by state, so it remembers the opener.
  const opener = useRef<HTMLElement | null>(null);
  const wasOpen = useRef(false);
  if (open && !wasOpen.current && typeof document !== "undefined") opener.current = document.activeElement as HTMLElement | null;
  wasOpen.current = open;
  const contentRef = useRef<HTMLDivElement>(null);
  // An Escape in the instant a list of choices or a dialog over this
  // drawer closes reaches no Radix layer; take it when nobody else did.
  useLostEscape(open, () => onOpenChange(false), contentRef);
  return (
    <RDialog.Root open={open} onOpenChange={onOpenChange}>
      <RDialog.Portal>
        <RDialog.Overlay className="fixed inset-0 z-40 bg-[var(--scrim)]" />
        <RDialog.Content ref={contentRef} data-testid={testid} aria-describedby={undefined} style={{ width }}
          onCloseAutoFocus={(e) => { e.preventDefault(); opener.current?.focus?.(); }}
          className={cx("fixed top-0 right-0 bottom-0 z-40 box-border flex max-w-full flex-col border-l border-line-2 bg-popover font-sans text-control text-fg outline-none", noCapture && "ph-no-capture")}>
          <div className="flex items-start gap-3 border-b border-line px-5 py-4">
            <div className="flex min-w-0 flex-1 flex-col">
              {kicker && <span className="text-xs font-semibold tracking-[0.04em] text-faint uppercase">{kicker}</span>}
              <RDialog.Title className="m-0 font-sans text-[15px] leading-[1.4] font-semibold wrap-anywhere">{title}</RDialog.Title>
            </div>
            <RDialog.Close asChild>
              <button type="button" aria-label="Close"
                className="-mr-1.5 grid size-7 flex-none cursor-pointer place-items-center rounded-s border-0 bg-transparent p-0 text-dim hover:bg-selection hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent">
                <Icon name="close" size={14} />
              </button>
            </RDialog.Close>
          </div>
          <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-5 py-4">{children}</div>
          {footer && <div className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3.5">{footer}</div>}
        </RDialog.Content>
      </RDialog.Portal>
    </RDialog.Root>
  );
}

/** Facts in a drawer as label and value pairs: Owner, State, Created. */
export function Facts({ rows }: { rows: [label: string, value: React.ReactNode][] }) {
  return (
    <dl className="m-0 grid grid-cols-[120px_minmax(0,1fr)] gap-x-4 gap-y-2.5">
      {rows.map(([label, value]) => (
        <React.Fragment key={label}>
          <dt className="text-faint">{label}</dt>
          <dd className="m-0 min-w-0 text-fg wrap-anywhere">{value}</dd>
        </React.Fragment>
      ))}
    </dl>
  );
}
