// 16px outline icons, stroke 1.8, drawn in the current text color. One set for the whole app, so
// screens stop hand-drawing SVG; add a glyph here when a screen needs a new one.
// An icon never shrinks: in a flex row beside long text WebKit squeezes an SVG to a dot unless it is
// told not to, so the size is pinned here rather than at every call site.
import React from "react";
import { cx } from "./cx";

const PATHS = {
  doc: "M4.5 1.75h4.75L12 4.5v9.75H4.5zM9.25 1.75V4.5H12M6.5 7.5h3.5M6.5 10h3.5",
  page: "M2.25 3h11.5v10H2.25zM2.25 5.75h11.5M4.25 4.4h.01M5.75 4.4h.01M5 8.25l-1.25 1.5L5 11.25M11 8.25l1.25 1.5L11 11.25",
  diagram: "M2.5 2.5h4v3h-4zM9.5 10.5h4v3h-4zM4.5 5.5v3.5a1.5 1.5 0 0 0 1.5 1.5h3.5",
  image: "M2.25 2.75h11.5v10.5H2.25zM2.25 11l3.5-3.5 3 3 2-2 3 3M10.5 5.75h.01",
  data: "M2.25 2.75h11.5v10.5H2.25zM2.25 6.25h11.5M2.25 9.75h11.5M6.25 2.75v10.5",
  file: "M4 1.75h5l3 3v9.5H4zM9 1.75v3h3",
  pin: "M6 2h4l-.5 4 2.5 2.5H4L6.5 6zM8 8.5v5.5",
  download: "M8 2v8.5M4.75 7.25 8 10.5l3.25-3.25M2.75 13.25h10.5",
  expand: "M9.5 2.5h4v4M13.5 2.5 9 7M6.5 13.5h-4v-4M2.5 13.5 7 9",
  collapse: "M13.5 2.5 9.5 6.5M9.5 3v3.5H13M2.5 13.5l4-4M6.5 13V9.5H3",
  compare: "M5 2.5v11M11 2.5v11M2.5 5H5M11 11h2.5M2.5 8H5M11 8h2.5",
  comment: "M2.5 3h11v7.5H7L4 13v-2.5H2.5z",
  restore: "M2.75 3v3.25H6M3.2 6A5.25 5.25 0 1 1 3 9.5",
  reveal: "M1.75 4.25h4.5l1.25 1.5h6.75v7.5H1.75zM1.75 4.25v-1.5h4",
  link: "M6.5 9.5l3-3M7 4.5l1-1a2.5 2.5 0 0 1 3.5 3.5l-1 1M9 11.5l-1 1a2.5 2.5 0 0 1-3.5-3.5l1-1",
  archive: "M2 3h12v3H2zM3 6v7.25h10V6M6.5 8.75h3",
  trash: "M2.75 4.25h10.5M6 4.25v-1.5h4v1.5M4 4.25l.6 9h6.8l.6-9M6.75 7v3.5M9.25 7v3.5",
  edit: "M10.5 2.5l3 3-8 8H2.5v-3zM9 4l3 3",
  close: "M4 4l8 8M12 4l-8 8",
  grid: "M2.5 2.5h4.5V7H2.5zM9 2.5h4.5V7H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z",
  list: "M5.5 4h8M5.5 8h8M5.5 12h8M2.5 4h.01M2.5 8h.01M2.5 12h.01",
  plus: "M8 3v10M3 8h10",
  server: "M2.5 2.5h11v4.5h-11zM2.5 9h11v4.5h-11zM5 4.75h.01M5 11.25h.01",
  pulse: "M1.75 8h3l1.75-4 3 8 1.75-4h3",
  search: "M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9zM10.25 10.25 13.5 13.5",
  library: "M2.5 2.5h2.5v11H2.5zM6.5 2.5H9v11H6.5zM10.25 3.25l2.4-.65 2.85 10.6-2.4.65z",
  "id-card": "M2.5 3.5h11v9h-11zM5 6.5h3M5 9.5h6",
  repository: "M4 2.5h8.5v11H4a1.5 1.5 0 0 1-1.5-1.5V4A1.5 1.5 0 0 1 4 2.5zM2.5 11.5A1.5 1.5 0 0 1 4 10h8.5M6 5.5h4",
  compass: "M13.5 8a5.5 5.5 0 1 1-11 0a5.5 5.5 0 1 1 11 0zM10.25 5.75 9 9 5.75 10.25 7 7z",
  fork: "M2.5 8h4l3-3.5h4M6.5 8l3 3.5h4M11.5 2.5l2 2-2 2M11.5 9.5l2 2-2 2",
  "shield-check": "M8 2l5 2v4c0 3-2.2 5-5 6c-2.8-1-5-3-5-6V4zM5.75 8l1.5 1.5 3-3",
  bell: "M4 11V7.5a4 4 0 0 1 8 0V11l1 1.5H3zM6.5 13.5a1.5 1.5 0 0 0 3 0",
  "arrow-up": "M8 13V3M4 7l4-4 4 4",
  "arrow-down": "M8 3v10M4 9l4 4 4-4",
  "chevron-right": "M6 3.5 10.5 8 6 12.5",
  "chevron-down": "M3.5 6 8 10.5 12.5 6",
  "up-down": "M5 6.25 8 3.25l3 3M5 9.75l3 3 3-3",
  check: "M3 8.5l3 3 7-7",
  home: "M2.5 7.5 8 2.75l5.5 4.75v6H10v-4H6v4H2.5z",
  inbox: "M2.5 9.5 4.25 3h7.5l1.75 6.5V13h-11zM2.5 9.5h3.25l1 1.75h2.5l1-1.75h3.25",
  people: "M6 7.5a2.25 2.25 0 1 0 0-4.5 2.25 2.25 0 0 0 0 4.5zM1.75 13c.3-2.1 2-3.25 4.25-3.25s3.95 1.15 4.25 3.25M10.75 7.25a1.9 1.9 0 0 0 0-3.8M12.25 9.9c1.2.4 1.85 1.4 2 3.1",
  usage: "M3 13.25V8.5M8 13.25V2.75M13 13.25V6",
  settings: "M2.5 4.5h6M11.5 4.5h2M10 3v3M2.5 11.5h2M7.5 11.5h6M6 10v3",
  open: "M9.5 2.5h4v4M13.5 2.5 8 8M11.5 9.5v4h-9v-9h4",
  lock: "M4 7.25h8v6.25H4zM5.75 7.25V5.5a2.25 2.25 0 0 1 4.5 0v1.75",
  more: "M3.5 8h.01M8 8h.01M12.5 8h.01",
  "side-chat": "M1.75 2.5h8.5v6H6L3.5 10.5v-2H1.75zM12.25 5.5h2v6H12.5v2l-2.5-2H7",
  decision: "M8 2a6 6 0 1 1 0 12A6 6 0 0 1 8 2zM6.3 6.3a1.8 1.8 0 1 1 2.4 1.7c-.5.2-.7.6-.7 1.1v.4M8 11.5h.01",
  worker: "M4 5h8v7H4zM8 2v3M6 8h.01M10 8h.01M6.5 10.5h3",
  computer: "M2 3h12v7.5H2zM6 13.5h4M8 10.5v3",
  window: "M2 3h12v10H2zM2 5.75h12M3.75 4.4h.01M5.25 4.4h.01",
  cloud: "M4.75 12.5a3 3 0 0 1-.4-5.97A4 4 0 0 1 12 6.1a3.2 3.2 0 0 1-.25 6.4z",
  "pull-request": "M4.5 2.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM4.5 5.5v5M4.5 10.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM11.5 10.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM11.5 10.5V6a2 2 0 0 0-2-2H7.5M9 2.5L7.5 4 9 5.5",
} as const;

export type IconName = keyof typeof PATHS;
export const ICON_NAMES = Object.keys(PATHS) as IconName[];

/** One icon. Decorative unless `label` is given, which names it for screen readers. */
export function Icon({ name, size = 16, label, className }: { name: IconName; size?: number; label?: string; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} className={cx("inline-block shrink-0 align-middle", className)}
      style={{ width: size, height: size }} role={label ? "img" : undefined}
      aria-label={label} aria-hidden={label ? undefined : true} focusable="false">
      <path d={PATHS[name]} fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round"
        vectorEffect="non-scaling-stroke" />
    </svg>
  );
}
