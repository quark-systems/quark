// A panel anchored to the control that opens it, for editing one thing in place (a dispatch
// candidate). Radix Popover gives it focus handling: focus moves in when it opens, Escape or a
// click outside closes it, and focus returns to the trigger.
import React from "react";
import { Popover as RPopover } from "radix-ui";
import { cx } from "./cx";

export function Popover({ trigger, open, onOpenChange, label, children, width = 360, align = "start", testid, onCloseAutoFocus }: {
  /** The element that opens it, given its own accessible name. */
  trigger: React.ReactElement;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** The panel's accessible name. */
  label: string;
  children: React.ReactNode;
  width?: number;
  align?: "start" | "center" | "end";
  testid?: string;
  /** Called before focus returns to the trigger; preventDefault keeps it where it is (another popover took over). */
  onCloseAutoFocus?: (e: Event) => void;
}) {
  return (
    <RPopover.Root open={open} onOpenChange={onOpenChange}>
      <RPopover.Trigger asChild>{trigger}</RPopover.Trigger>
      <RPopover.Portal>
        <RPopover.Content align={align} sideOffset={6} collisionPadding={12} aria-label={label} data-testid={testid}
          role="dialog" style={{ width }} onCloseAutoFocus={onCloseAutoFocus}
          className={cx(
            "z-50 flex max-h-(--radix-popover-content-available-height) max-w-[calc(100vw-24px)] flex-col gap-3 overflow-y-auto",
            "rounded-l border border-line-2 bg-popover p-3.5 font-sans text-control text-fg shadow-popover outline-none",
          )}>
          {children}
        </RPopover.Content>
      </RPopover.Portal>
    </RPopover.Root>
  );
}
