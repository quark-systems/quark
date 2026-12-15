// A box for several short values typed or pasted in one go: the GitHub usernames and emails on an
// invitation. Enter, comma or space ends a token; pasting a list splits it; Backspace in an empty
// box removes the last one. A token that fails `valid` is outlined in red and stays, so it can be
// fixed or removed, and the caller counts only the good ones.
import React, { useRef, useState } from "react";
import { cx } from "./cx";
import { addTokens, splitTokens } from "./text";

export function TokenInput({ value, onChange, valid, label, placeholder, disabled, testid }: {
  value: string[];
  onChange: (tokens: string[]) => void;
  /** Whether a token is acceptable. Left out, every token is. */
  valid?: (token: string) => boolean;
  /** What the tokens are, for screen readers: "People to invite". */
  label: string;
  /** Shown while empty: "GitHub usernames or emails". */
  placeholder?: string;
  disabled?: boolean;
  testid?: string;
}) {
  const [draft, setDraft] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const commit = (text: string) => {
    const more = splitTokens(text);
    if (more.length) onChange(addTokens(value, more));
    setDraft("");
  };
  return (
    <div data-testid={testid} onClick={() => input.current?.focus()}
      className={cx("box-border flex min-h-10 min-w-0 cursor-text flex-wrap items-center gap-1.5 rounded-m border border-line-2 bg-surface-1 px-2 py-[5px] transition-[border-color,box-shadow]",
        "focus-within:border-accent focus-within:ring-3 focus-within:ring-accent-soft", disabled && "opacity-55")}>
      {value.map((t) => {
        const bad = valid ? !valid(t) : false;
        return (
          <span key={t} data-bad={bad || undefined} title={bad ? "Not a GitHub username or an email" : undefined}
            className={cx("inline-flex h-6 max-w-full items-center gap-1 rounded-s bg-selection-strong py-0 pr-1 pl-2 font-sans text-s", bad ? "text-danger-fg ring-1 ring-red/50 ring-inset" : "text-fg")}>
            <span className="min-w-0 truncate">{t}</span>
            <button type="button" disabled={disabled} aria-label={`Remove ${t}`} onClick={(e) => { e.stopPropagation(); onChange(value.filter((x) => x !== t)); input.current?.focus(); }}
              className="grid size-4 flex-none cursor-pointer place-items-center rounded-[3px] border-0 bg-transparent p-0 text-dim hover:bg-fg/15 hover:text-fg focus-visible:outline-2 focus-visible:outline-accent">
              <svg width="8" height="8" viewBox="0 0 8 8" aria-hidden="true"><path d="M1 1l6 6M7 1 1 7" stroke="currentColor" strokeWidth="1.4" fill="none" /></svg>
            </button>
          </span>
        );
      })}
      <input ref={input} value={draft} disabled={disabled} aria-label={label} placeholder={value.length ? undefined : placeholder}
        autoComplete="off" autoCapitalize="off" spellCheck={false} data-testid={testid ? `${testid}-input` : undefined}
        onChange={(e) => { const v = e.target.value; if (/[\s,;]/.test(v)) commit(v); else setDraft(v); }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && draft.trim()) { e.preventDefault(); commit(draft); }
          else if (e.key === "Backspace" && !draft && value.length) onChange(value.slice(0, -1));
        }}
        onPaste={(e) => { e.preventDefault(); commit(draft + e.clipboardData.getData("text")); }}
        onBlur={() => { if (draft.trim()) commit(draft); }}
        className="h-6 min-w-[120px] flex-1 border-0 bg-transparent p-0 font-sans text-control text-fg outline-none placeholder:text-faint" />
    </div>
  );
}
