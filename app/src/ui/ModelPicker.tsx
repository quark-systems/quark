// Picks a model from the ones a harness offers, or takes one typed by hand (docs/design-system:
// ModelPicker). The list comes from the harness (its own catalog, or the models its manifest
// names) and from models already used nearby; "Other" takes any id the list leaves out.
import React, { useState } from "react";
import { Popover as RPopover } from "radix-ui";
import { cx } from "./cx";
import { controlClass } from "./form";

export interface ModelChoice {
  id: string;
  /** A short note on the right: "default", "in your rules". */
  note?: string;
}

export function ModelPicker({ value, onChange, choices, label, placeholder = "Harness default", loading, error, testid }: {
  /** The model, or "" for the harness's default. */
  value: string;
  onChange: (model: string) => void;
  choices: ModelChoice[];
  /** The control's accessible name, e.g. "Candidate 2 model". */
  label: string;
  /** What "" means. */
  placeholder?: string;
  /** The harness's list is being read. */
  loading?: boolean;
  /** Why the harness's list could not be read. */
  error?: string | null;
  testid?: string;
}) {
  const [open, setOpen] = useState(false);
  const [other, setOther] = useState("");
  const pick = (m: string) => { onChange(m); setOpen(false); setOther(""); };
  const listed = choices.some((c) => c.id === value);
  const rows: ModelChoice[] = [{ id: "" }, ...choices, ...(value && !listed ? [{ id: value, note: "custom" }] : [])];
  const option = cx("flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-s border-0 bg-transparent px-2 text-left font-sans text-control text-fg",
    "hover:bg-selection focus-visible:bg-selection focus-visible:outline-none");
  return (
    <RPopover.Root open={open} onOpenChange={setOpen}>
      <RPopover.Trigger aria-label={label} data-testid={testid} aria-haspopup="listbox" role="combobox" aria-expanded={open}
        className={controlClass({ mono: !!value }, "flex cursor-pointer items-center justify-between gap-2 text-left")}>
        <span className={cx("min-w-0 truncate", !value && "font-sans text-dim")}>{value || placeholder}</span>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" className="shrink-0 text-dim"><path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" /></svg>
      </RPopover.Trigger>
      <RPopover.Portal>
        <RPopover.Content align="start" sideOffset={4} collisionPadding={12}
          className="z-[60] flex max-h-[min(360px,var(--radix-popover-content-available-height))] w-(--radix-popover-trigger-width) min-w-[240px] flex-col overflow-hidden rounded-m bg-popover text-fg shadow-popover">
          <div role="listbox" aria-label={`${label} choices`} className="flex min-h-0 flex-col overflow-y-auto p-1">
            {rows.map((c) => (
              <button type="button" role="option" aria-selected={c.id === value} key={c.id || "\u0000default"} className={option}
                onClick={() => pick(c.id)} data-testid="model-choice">
                <span className={cx("min-w-0 flex-1 truncate", c.id ? "font-mono text-s" : "text-dim")}>{c.id || placeholder}</span>
                {c.note && <span className="shrink-0 text-s text-dim">{c.note}</span>}
                <span className="inline-flex w-3 shrink-0 text-accent">{c.id === value && <Check />}</span>
              </button>
            ))}
            {loading && <span className="px-2 py-1.5 font-sans text-s text-dim">Reading the harness's models…</span>}
            {error && <span className="px-2 py-1.5 font-sans text-s text-dim wrap-anywhere" data-testid="model-list-error">Could not read the harness's models: {error}</span>}
          </div>
          <form className="flex flex-col gap-1 border-t border-line p-2"
            onSubmit={(e) => { e.preventDefault(); if (other.trim()) pick(other.trim()); }}>
            <label className="font-sans text-s text-dim" htmlFor={`${label}-other`}>Other: a model the list doesn't show</label>
            <div className="flex gap-1.5">
              <input id={`${label}-other`} value={other} onChange={(e) => setOther(e.target.value)} placeholder="model id" aria-label={`${label}, other`}
                className={controlClass({ mono: true }, "min-w-0 flex-1")} />
              <button type="submit" disabled={!other.trim()}
                className="h-control shrink-0 cursor-pointer rounded-m border border-line-2 bg-surface-2 px-2.5 font-sans text-control text-fg disabled:cursor-default disabled:text-dim">Use</button>
            </div>
          </form>
        </RPopover.Content>
      </RPopover.Portal>
    </RPopover.Root>
  );
}

function Check() {
  return <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 6.5 5 9l4.5-6" fill="none" stroke="currentColor" strokeWidth="1.6" /></svg>;
}
