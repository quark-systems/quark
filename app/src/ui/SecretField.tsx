// The one place a key or token is pasted. Always masked, with no reveal button, and never filled
// from the server: a secret that is already stored shows as "Connected" on its row, not as dots
// here. Paste reads the clipboard; Clear empties the field.
import React, { useRef } from "react";
import { cx } from "./cx";
import { Spinner } from "./Dialog";
import { FieldError } from "./form";
import { Icon } from "./Icon";
import { StateShape } from "./StatePill";

export type SecretState = "idle" | "checking" | "ok" | "error";

const IN_BUTTON = "h-[26px] flex-none cursor-pointer rounded-s border-0 bg-selection-strong px-2 font-sans text-s text-fg hover:bg-fg/15 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent";

export function SecretField({ value, onChange, label, state = "idle", error, placeholder = "Paste it here", name = "quark-secret", testid }: {
  value: string;
  onChange: (value: string) => void;
  /** What is pasted, for screen readers: "Anthropic API key". */
  label: string;
  state?: SecretState;
  /** Under the field when refused: what went wrong and what to do. */
  error?: React.ReactNode;
  placeholder?: string;
  /** Never "password", so password managers do not offer to save it. */
  name?: string;
  testid?: string;
}) {
  const input = useRef<HTMLInputElement>(null);
  const busy = state === "checking";
  const paste = async () => {
    try {
      const text = (await navigator.clipboard.readText()).trim();
      if (text) onChange(text);
    } catch { /* The browser refused: the field takes focus so the usual paste shortcut works. */ }
    input.current?.focus();
  };
  return (
    <div className="ph-no-capture flex min-w-0 flex-col gap-2" ph-no-capture="">
      <div data-state={state} data-testid={testid}
        className={cx("box-border flex h-control min-w-0 items-center gap-2 rounded-m border bg-surface-1 pr-1 pl-2.5 transition-[border-color,box-shadow]",
          "focus-within:border-accent focus-within:ring-3 focus-within:ring-accent-soft",
          state === "error" ? "border-red focus-within:border-red focus-within:ring-red/20" : state === "ok" ? "border-green/50" : "border-line-2")}>
        <Icon name="lock" size={14} className="text-faint" />
        <input ref={input} type="password" name={name} value={value} aria-label={label} aria-invalid={state === "error" || undefined}
          placeholder={placeholder} autoComplete="off" autoCorrect="off" autoCapitalize="off" spellCheck={false} readOnly={busy || state === "ok"}
          data-1p-ignore="true" data-lpignore="true" data-testid={testid ? `${testid}-input` : undefined}
          onChange={(e) => onChange(e.target.value.trim())}
          className={cx("h-full min-w-0 flex-1 border-0 bg-transparent p-0 font-mono text-s outline-none placeholder:font-sans placeholder:text-control placeholder:text-faint", busy ? "text-dim" : "text-fg")} />
        {busy && <span className="inline-flex flex-none items-center gap-1.5 pr-1.5 font-sans text-s text-dim" role="status"><Spinner />Checking</span>}
        {state === "ok" && <span className="inline-flex flex-none items-center gap-1.5 pr-1.5 font-sans text-s text-fg" role="status"><StateShape state="done" />Accepted</span>}
        {!busy && state !== "ok" && (value
          ? <button type="button" className={IN_BUTTON} onClick={() => { onChange(""); input.current?.focus(); }}>Clear</button>
          : <button type="button" className={IN_BUTTON} onClick={() => void paste()}>Paste</button>)}
      </div>
      {state === "error" && error && <FieldError>{error}</FieldError>}
    </div>
  );
}
