// A dropdown menu opened from a button: groups of actions and one-of-a-set choices, with
// Radix's keyboard handling (arrows, type-ahead, Escape returns focus to the trigger).
import React, { useEffect, useState } from "react";
import { DropdownMenu } from "radix-ui";
import { cx } from "./cx";

/** `description` is a second line under the label: what a role may do. */
export interface MenuOption { value: string; label: string; icon?: React.ReactNode; description?: string }
export interface MenuAction { label: string; icon?: React.ReactNode; onSelect: () => void; detail?: React.ReactNode; testid?: string; muted?: boolean;
  /** Removes or deletes something. Put it last in its own group and end the label with … when a Dialog follows. */
  danger?: boolean; description?: React.ReactNode; disabled?: boolean;
  /** Whether this is the one in use, among actions that switch between things: shown with a tick, and read out. */
  current?: boolean;
  /** A second thing to do with the same row, as an icon button at its end (open it in a new window). */
  aside?: { icon: React.ReactNode; label: string; onSelect: () => void; testid?: string }
  /** The label names a person, so picking it sends no element text. */
  person?: boolean }
/** A switch that stays in the menu: checked shows a tick, and picking it does not close the menu. */
export interface MenuCheckbox { label: string; checked: boolean; onCheckedChange: (checked: boolean) => void; icon?: React.ReactNode; detail?: React.ReactNode; testid?: string }
/** One group of the menu: a choice from a set (shown with a check), a switch with any actions under it, several switches, or a list of actions. */
export type MenuGroup = { label?: string } & (
  | { value: string; options: MenuOption[]; onChange: (value: string) => void }
  | { checkbox: MenuCheckbox; actions?: MenuAction[] }
  | { checkboxes: MenuCheckbox[] }
  | { actions: MenuAction[] }
);

const ITEM = "flex min-h-8 cursor-pointer select-none items-center gap-2.5 rounded-s px-2 text-control text-fg outline-none data-[highlighted]:bg-selection";
/** A label with an optional second line. */
function text(label: string, description?: React.ReactNode) {
  return (
    <span className="flex min-w-0 flex-1 flex-col py-1 wrap-anywhere">
      <span>{label}</span>
      {description && <span className="text-s text-dim">{description}</span>}
    </span>
  );
}
const ICON = "inline-flex w-4 shrink-0 justify-center text-dim";

function Check() {
  return <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>;
}

function checkboxItem(c: MenuCheckbox) {
  return (
    <DropdownMenu.CheckboxItem key={c.label} checked={c.checked} onCheckedChange={c.onCheckedChange}
      className={ITEM} onSelect={(e) => e.preventDefault()} data-testid={c.testid}>
      <span className={ICON}>{c.icon}</span>
      <span className="min-w-0 flex-1 wrap-anywhere">{c.label}</span>
      {c.detail != null && <span className="shrink-0 text-s text-dim">{c.detail}</span>}
      <span className="inline-flex w-3.5 justify-center"><DropdownMenu.ItemIndicator className="inline-flex text-fg"><Check /></DropdownMenu.ItemIndicator></span>
    </DropdownMenu.CheckboxItem>
  );
}

function item(a: MenuAction) {
  const key = a.testid ?? a.label;
  const main = (
    <DropdownMenu.Item key={key} className={cx(ITEM, a.aside && "flex-1 min-w-0", a.muted && "text-dim", a.danger && "text-danger-fg", "data-[disabled]:cursor-default data-[disabled]:text-faint")}
      onSelect={a.onSelect} disabled={a.disabled} data-testid={a.testid} data-muted={a.muted ? "true" : undefined}
      {...(a.person ? { "data-person-text": "1" } : undefined)}
      {...(a.current === undefined ? {} : { role: "menuitemradio", "aria-checked": a.current })}>
      <span className={cx(ICON, a.danger && "text-danger-fg")}>{a.icon}</span>
      {text(a.label, a.description)}
      {a.current && <span className="inline-flex shrink-0 text-accent"><Check /></span>}
      {a.detail && <span className="shrink-0 text-s text-dim">{a.detail}</span>}
    </DropdownMenu.Item>
  );
  if (!a.aside) return main;
  return (
    <div key={key} role="none" className="flex items-center gap-0.5">
      {main}
      <DropdownMenu.Item aria-label={a.aside.label} title={a.aside.label} onSelect={a.aside.onSelect} data-testid={a.aside.testid}
        className="grid size-8 shrink-0 cursor-pointer place-items-center rounded-s text-dim outline-none data-[highlighted]:bg-selection data-[highlighted]:text-fg">
        {a.aside.icon}
      </DropdownMenu.Item>
    </div>
  );
}

/** A menu under `trigger` (a button element, given its own aria-label). */
export function Menu({ trigger, groups, align = "start", label, onOpen, width }: {
  trigger: React.ReactElement;
  groups: MenuGroup[];
  align?: "start" | "end";
  /** The menu's accessible name. */
  label: string;
  /** Called as it opens, to refresh what it lists. */
  onOpen?: () => void;
  /** A fixed width, for rows whose names and second lines vary. */
  width?: number;
}) {
  // Controlled, so Escape closes the menu even nested inside a Dialog whose layer
  // Radix still counts as highest: the drawer's Escape handler must not run then.
  const [open, setOpen] = useState(false);
  // Escape closes this menu and only this menu, even nested in a Dialog: at window
  // capture it runs before Radix's document listeners, which may still see the
  // Dialog's layer as the highest one.
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.stopPropagation(); setOpen(false); }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open]);
  return (
    <DropdownMenu.Root open={open} onOpenChange={(o) => { setOpen(o); if (o) onOpen?.(); }}>
      <DropdownMenu.Trigger asChild>{trigger}</DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content align={align} sideOffset={6} aria-label={label} data-testid="ui-menu" style={{ width }}
          onEscapeKeyDown={(e) => { e.preventDefault(); setOpen(false); }}
          className="z-50 min-w-56 max-w-[min(420px,var(--radix-dropdown-menu-content-available-width))] rounded-l bg-popover p-1.5 font-sans shadow-popover [animation:popover-open_var(--motion-panel-duration)_var(--motion-pop-ease)]">
          {groups.map((g, i) => (
            <React.Fragment key={i}>
              {i > 0 && <DropdownMenu.Separator className="mx-1 my-1.5 h-px bg-line" />}
              <DropdownMenu.Group>
                {g.label && <DropdownMenu.Label className="px-2 pt-1 pb-1 text-xs font-semibold uppercase tracking-[0.04em] text-faint">{g.label}</DropdownMenu.Label>}
                {"options" in g ? (
                  <DropdownMenu.RadioGroup value={g.value} onValueChange={g.onChange}>
                    {g.options.map((o) => (
                      <DropdownMenu.RadioItem key={o.value} value={o.value} className={ITEM} onSelect={(e) => e.preventDefault()}>
                        <span className={ICON}>{o.icon}</span>
                        {text(o.label, o.description)}
                        <DropdownMenu.ItemIndicator className="inline-flex text-fg"><Check /></DropdownMenu.ItemIndicator>
                      </DropdownMenu.RadioItem>
                    ))}
                  </DropdownMenu.RadioGroup>
                ) : "checkbox" in g ? (<>
                  {checkboxItem(g.checkbox)}
                  {g.actions?.map(item)}
                </>) : "checkboxes" in g ? g.checkboxes.map(checkboxItem) : g.actions.map(item)}
              </DropdownMenu.Group>
            </React.Fragment>
          ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}
