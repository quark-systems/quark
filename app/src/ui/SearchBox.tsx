// A search box with suggestions under it, as on Settings: type to filter, and pick a suggestion to jump
// straight to it. A combobox in ARIA terms: arrow keys move through the suggestions, Enter picks the
// highlighted one (the first by default), Escape closes the list and then clears the box.
import React, { useId, useState } from "react";
import { Icon } from "./Icon";
import { cx } from "./cx";

export interface SearchSuggestion {
  id: string;
  /** What it is, e.g. "Section" or "Setting". */
  kind?: string;
  label: React.ReactNode;
  /** A second line, e.g. where it lives. */
  detail?: React.ReactNode;
}

export function SearchBox({ value, onChange, label, placeholder, suggestions = [], suggestionsLabel, onPick, inputRef, testid }: {
  value: string; onChange: (v: string) => void;
  /** Names the box for screen readers; the placeholder is only an example. */
  label: string; placeholder?: string;
  /** Shown while the box has focus; the caller filters them by `value`. */
  suggestions?: SearchSuggestion[];
  /** The heading over the suggestions, e.g. "Jump to". */
  suggestionsLabel?: string;
  onPick?: (id: string) => void;
  inputRef?: React.Ref<HTMLInputElement>;
  testid?: string;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const list = useId();
  const shown = open && suggestions.length > 0;
  const at = Math.min(active, suggestions.length - 1);
  const pick = (id: string) => { setOpen(false); onPick?.(id); };

  const onKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setOpen(true);
      const n = suggestions.length;
      if (n) setActive((at + (e.key === "ArrowDown" ? 1 : n - 1)) % n);
    } else if (e.key === "Enter") {
      if (shown && suggestions[at]) { e.preventDefault(); pick(suggestions[at].id); }
    } else if (e.key === "Escape") {
      if (shown) { e.preventDefault(); setOpen(false); } else if (value) { e.preventDefault(); onChange(""); }
    }
  };

  return (
    <div className="relative" data-testid={testid}>
      <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-dim"><Icon name="search" size={14} /></span>
      <input ref={inputRef} type="search" role="combobox" aria-label={label} aria-expanded={shown} aria-controls={list} aria-autocomplete="list"
        aria-activedescendant={shown ? `${list}-${at}` : undefined}
        value={value} placeholder={placeholder}
        onChange={(e) => { onChange(e.target.value); setActive(0); setOpen(true); }}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onKeyDown={onKeyDown}
        data-testid={testid ? `${testid}-input` : undefined}
        className={cx(
          "box-border h-control w-full min-w-0 rounded-m border border-line-2 bg-surface-1 pr-8 pl-8 font-sans text-control text-fg outline-none",
          "transition-[border-color,box-shadow] placeholder:text-faint hover:border-fg/20 focus:border-accent focus:ring-3 focus:ring-accent-soft",
          "[&::-webkit-search-cancel-button]:hidden",
        )} />
      {value && (
        <button type="button" aria-label={`Clear ${label.toLowerCase()}`} title="Clear"
          onMouseDown={(e) => e.preventDefault()} onClick={() => onChange("")}
          className="absolute top-1/2 right-1.5 inline-flex size-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded-s border-0 bg-transparent p-0 text-dim hover:bg-selection hover:text-fg">
          <Icon name="close" size={12} />
        </button>
      )}
      <div id={list} role="listbox" aria-label={suggestionsLabel ?? "Suggestions"} hidden={!shown}
        // Without Tailwind's preflight, `hidden` alone loses to a display class.
        className={cx("absolute top-[calc(100%+4px)] left-0 z-40 w-[min(380px,90vw)] flex-col gap-0.5 rounded-m bg-popover p-1.5 shadow-popover", shown ? "flex" : "hidden")}
        data-testid={testid ? `${testid}-suggestions` : undefined}>
        {suggestionsLabel && <div className="px-2 pt-1 pb-1.5 font-sans text-xs font-semibold tracking-[0.04em] text-dim uppercase">{suggestionsLabel}</div>}
        {suggestions.map((s, i) => (
          <div key={s.id} id={`${list}-${i}`} role="option" aria-selected={i === at}
            onMouseDown={(e) => { e.preventDefault(); pick(s.id); }} onMouseEnter={() => setActive(i)}
            data-testid={testid ? `${testid}-suggestion` : undefined}
            className={cx("flex cursor-pointer items-start gap-2.5 rounded-s px-2 py-1.5", i === at && "bg-selection-strong")}>
            {s.kind && <span className="w-14 shrink-0 pt-0.5 font-mono text-xs text-dim">{s.kind}</span>}
            <span className="flex min-w-0 flex-col">
              <span className="font-sans text-control text-fg">{s.label}</span>
              {s.detail && <span className="font-sans text-s text-dim">{s.detail}</span>}
            </span>
          </div>
        ))}
        <div className="mt-1 border-t border-line px-2 pt-1.5 pb-0.5 font-sans text-xs text-dim">↑↓ move · ↵ jump · Esc close</div>
      </div>
    </div>
  );
}
