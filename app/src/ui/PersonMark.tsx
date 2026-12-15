// A person's round mark: their GitHub avatar, wherever their full name appears. Their initials
// show only while the picture loads or if it fails.
import React, { useState } from "react";
import { cx } from "./cx";
import { avatarSrc, initials } from "./text";

const SIZE = { 18: "size-[18px] text-[8px]", 24: "size-6 text-[10px]", 40: "size-10 text-m" } as const;

export function PersonMark({ name, login, avatarUrl, size = 24, label, className }: {
  /** Their full name, or their username when that is all there is. */
  name: string;
  /** Their GitHub username. */
  login?: string | null;
  /** The avatar_url GitHub gave at sign-in; used before the username. */
  avatarUrl?: string | null;
  size?: 18 | 24 | 40;
  /** Names the mark when no name stands beside it. Left out, the mark is decoration. */
  label?: string;
  className?: string;
}) {
  const src = avatarSrc(size, { avatarUrl, login });
  // Remembered per picture, so a new person in the same row starts from initials again.
  const [seen, setSeen] = useState<{ src: string; state: "loaded" | "failed" } | null>(null);
  const state = src && seen?.src === src ? seen.state : "loading";
  return (
    <span role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true} data-testid="person-mark"
      className={cx("relative inline-grid flex-none place-items-center overflow-hidden rounded-full bg-selection-strong font-sans font-semibold tracking-[0.02em] text-dim select-none", SIZE[size], className)}>
      {state !== "loaded" && initials(name)}
      {src && state !== "failed" && (
        <img src={src} alt="" width={size} height={size} draggable={false} loading="lazy" referrerPolicy="no-referrer"
          onLoad={() => setSeen({ src, state: "loaded" })} onError={() => setSeen({ src, state: "failed" })}
          className={cx("absolute inset-0 size-full object-cover", state !== "loaded" && "opacity-0")} />
      )}
    </span>
  );
}
