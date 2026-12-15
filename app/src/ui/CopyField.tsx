// A read-only value to copy, such as an invitation link: shown in mono with its middle cut out,
// and a Copy button that says Copied for two seconds.
import React, { useEffect, useState } from "react";
import { middleTruncate } from "./text";

export function CopyField({ value, label, max = 44, onCopied, testid }: {
  value: string;
  /** What the value is, for screen readers: "Invitation link". */
  label: string;
  /** The most characters to show; the rest is cut from the middle. The whole value is always what is copied. */
  max?: number;
  /** After a copy, for a toast or a count. */
  onCopied?: () => void;
  testid?: string;
}) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const t = setTimeout(() => setState("idle"), 2000);
    return () => clearTimeout(t);
  }, [state]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setState("copied"); onCopied?.();
    } catch { setState("failed"); }
  };
  return (
    <div data-testid={testid} className="box-border flex h-control min-w-0 items-center gap-2 rounded-m border border-line-2 bg-surface-1 pr-1 pl-2.5">
      {/* Selectable, so the value can still be copied by hand when the browser refuses the button. */}
      <span role="textbox" aria-readonly="true" aria-label={label} title={value} tabIndex={0}
        className="min-w-0 flex-1 truncate font-mono text-s text-dim select-all focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent">{middleTruncate(value, max)}</span>
      <button type="button" onClick={() => void copy()} aria-label={`Copy ${label.toLowerCase()}`} data-testid={testid ? `${testid}-copy` : undefined}
        className="h-[26px] min-w-14 flex-none cursor-pointer rounded-s border-0 bg-selection-strong px-2 font-sans text-s text-fg hover:bg-fg/15 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent">
        <span aria-live="polite">{state === "copied" ? "Copied" : state === "failed" ? "Select it" : "Copy"}</span>
      </button>
    </div>
  );
}
