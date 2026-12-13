// The design system's parts the console uses (docs/design-system: Button, FilterChip, StatePill,
// StatusDot, ProductMark), drawn with the classes in console.css.
import React from "react";
import type { PillState } from "./model";

export function Mark({ label = "Quark" }: { label?: string }) {
  return (
    <span className="qs-mark">
      <span className="qs-mark-tile" aria-hidden="true">
        <svg width="15" height="15" viewBox="0 0 100 100" focusable="false">
          <path d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" strokeWidth="15" strokeLinejoin="round" />
          <circle cx="40" cy="60" r="11" fill="currentColor" /><circle cx="80" cy="20" r="13" fill="currentColor" />
        </svg>
      </span>
      <span>{label}</span>
    </span>
  );
}

type Variant = "primary" | "secondary" | "ghost" | "danger";

export function Button({ variant = "secondary", small, className, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement> & { variant?: Variant; small?: boolean }) {
  return <button type="button" {...props} className={["qs-btn", `qs-btn-${variant}`, small && "qs-btn-sm", className].filter(Boolean).join(" ")} />;
}

export function FilterChip({ label, count, selected, onClick }: { label: string; count?: number; selected?: boolean; onClick?: () => void }) {
  return (
    <button type="button" className="qs-chip" aria-pressed={!!selected} onClick={onClick}>
      {label}{count !== undefined && <span className="qs-chip-count">{count}</span>}
    </button>
  );
}

export function StatePill({ state, label }: { state: PillState; label: string }) {
  return <span className={`qs-state qs-state-${state}`} data-state={state}><span className={`qs-shape qs-shape-${state}`} aria-hidden="true" />{label}</span>;
}

export type DotStatus = "ok" | "warn" | "danger" | "idle" | "busy";
export function Dot({ status }: { status: DotStatus }) {
  return <span className={`qs-dot qs-dot-${status}`} aria-hidden="true" />;
}
