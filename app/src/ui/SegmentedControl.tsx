// A small one-of-a-set switch shown as joined buttons (Grid / List). Radix ToggleGroup gives it
// arrow-key movement and the radio semantics.
import React from "react";
import { ToggleGroup } from "radix-ui";
import { cx } from "./cx";

export interface Segment<T extends string> { value: T; label: string; icon?: React.ReactNode; iconOnly?: boolean }

export function SegmentedControl<T extends string>({ value, onChange, segments, label, testid, size = "md", stretch = false }: {
  value: T; onChange: (v: T) => void; segments: Segment<T>[]; label: string; testid?: string;
  /** `sm` is 26px tall, for a control inside a row. */
  size?: "sm" | "md";
  /** Fill the width: segments grow to share the room, and never cut their words. */
  stretch?: boolean;
}) {
  return (
    <ToggleGroup.Root type="single" value={value} aria-label={label} data-testid={testid}
      onValueChange={(v) => { if (v) onChange(v as T); }}
      className={cx("items-center rounded-m border border-line-2 bg-surface-1 p-0.5", size === "sm" ? "h-[26px]" : "h-control",
        stretch ? "flex w-full" : "inline-flex")}>
      {segments.map((s) => (
        <ToggleGroup.Item key={s.value} value={s.value} aria-label={s.label} title={s.label} data-testid={testid ? `${testid}-${s.value}` : undefined}
          className={cx(
            "inline-flex h-full cursor-pointer items-center justify-center gap-1.5 rounded-s border-0 bg-transparent px-2 text-dim transition-colors",
            stretch ? "flex-[1_0_auto] whitespace-nowrap" : "min-w-0",
            size === "sm" ? "text-s" : "text-control",
            "hover:text-fg focus-visible:outline-2 focus-visible:outline-accent data-[state=on]:bg-selection-strong data-[state=on]:text-fg",
          )}>
          {s.icon}{!s.iconOnly && <span className={stretch ? undefined : "truncate"}>{s.label}</span>}
        </ToggleGroup.Item>
      ))}
    </ToggleGroup.Root>
  );
}
