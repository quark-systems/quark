// A read-only value to copy, such as an invitation link: shown in mono with its middle cut out,
// and a Copy button that says Copied for two seconds.
//
// Always protected: every CopyField carries `ph-no-capture`, so click capture (and replay,
// which is off) leave its value, its attributes and clicks on it out of usage analytics at
// both levels. The whole value is always what is copied, but it goes into `title` only when
// `hoverTitle` is on: a plain value (a short name, a command, an id) whose full text the
// long-text rule asks for on hover. A value shown once never gets `title`.
import React, { useEffect, useState } from "react";
import { middleTruncate } from "./text";

export function CopyField({ value, label, max = 44, onCopied, testid, hoverTitle = false, describedBy }: {
  value: string;
  /** What the value is, for screen readers: "Invitation link". Never a person's name or the value. */
  label: string;
  /** The most characters to show; the rest is cut from the middle. The whole value is always what is copied. */
  max?: number;
  /** After a copy, for a toast or a count. */
  onCopied?: () => void;
  testid?: string;
  /** Show the whole value on hover. Off by default; on only for a plain, non-sensitive value. */
  hoverTitle?: boolean;
  /** Id of a visible element that distinguishes this field (a person's name beside several links). */
  describedBy?: string;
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
    <div data-testid={testid} className="box-border flex h-control min-w-0 items-center gap-2 rounded-m border border-line-2 bg-surface-1 pr-1 pl-2.5 ph-no-capture">
      {/* Selectable, so the value can still be copied by hand when the browser refuses the button. */}
      <span role="textbox" aria-readonly="true" aria-label={label} {...(hoverTitle ? { title: value } : {})} tabIndex={0}
        className="min-w-0 flex-1 truncate font-mono text-s text-dim select-all focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent">{middleTruncate(value, max)}</span>
      <button type="button" onClick={() => void copy()} aria-label={`Copy ${label.toLowerCase()}`} aria-describedby={describedBy} data-testid={testid ? `${testid}-copy` : undefined}
        className="h-[26px] min-w-14 flex-none cursor-pointer rounded-s border-0 bg-selection-strong px-2 font-sans text-s text-fg hover:bg-fg/15 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent">
        <span aria-live="polite">{state === "copied" ? "Copied" : state === "failed" ? "Select it" : "Copy"}</span>
      </button>
    </div>
  );
}
