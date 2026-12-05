// A small one-of-a-set switch shown as joined buttons (Grid / List). Radix ToggleGroup gives it
// arrow-key movement and the radio semantics.
import React from "react";
import { ToggleGroup } from "radix-ui";
import { cx } from "./cx";

export interface Segment<T extends string> { value: T; label: string; icon?: React.ReactNode; iconOnly?: boolean }

export function SegmentedControl<T extends string>({ value, onChange, segments, label, testid }: {
  value: T; onChange: (v: T) => void; segments: Segment<T>[]; label: string; testid?: string;
}) {
  return (
    <ToggleGroup.Root type="single" value={value} aria-label={label} data-testid={testid}
      onValueChange={(v) => { if (v) onChange(v as T); }}
      className="inline-flex h-control items-center rounded-m border border-line-2 bg-surface-1 p-0.5">
      {segments.map((s) => (
        <ToggleGroup.Item key={s.value} value={s.value} aria-label={s.label} title={s.label} data-testid={testid ? `${testid}-${s.value}` : undefined}
          className={cx(
            "inline-flex h-full cursor-pointer items-center gap-1.5 rounded-s border-0 bg-transparent px-2 text-control text-dim transition-colors",
            "hover:text-fg focus-visible:outline-2 focus-visible:outline-accent data-[state=on]:bg-selection-strong data-[state=on]:text-fg",
          )}>
          {s.icon}{!s.iconOnly && s.label}
        </ToggleGroup.Item>
      ))}
    </ToggleGroup.Root>
  );
}
