// A message that sits in the page above the content it is about, for as long as it is true: a
// runtime that can't wake, a licence that changed, a connection that works. Not dismissible; it
// goes when its cause goes. For "saved" after an action, use a toast instead.
import React from "react";
import { cx } from "./cx";
import { PillState, StateShape } from "./StatePill";

export type BannerTone = "danger" | "warn" | "info" | "ok" | "neutral";

const LOOK: Record<BannerTone, { border: string; shape: PillState }> = {
  danger: { border: "border-red/50", shape: "failed" },
  warn: { border: "border-yellow/50", shape: "warn" },
  info: { border: "border-blue/40", shape: "busy" },
  ok: { border: "border-green/40", shape: "done" },
  neutral: { border: "border-line-2", shape: "idle" },
};

export function Banner({ tone = "neutral", title, children, action, testid }: {
  tone?: BannerTone;
  /** The fact, in bold: "Leo Marsh's runtime can't wake." */
  title: React.ReactNode;
  /** The reason or what to do, one sentence. */
  children?: React.ReactNode;
  /** One button or link that fixes it. */
  action?: React.ReactNode;
  testid?: string;
}) {
  const look = LOOK[tone];
  return (
    <div role={tone === "danger" ? "alert" : "status"} data-testid={testid} data-tone={tone}
      className={cx("flex min-w-0 items-center gap-3 rounded-m border bg-surface-2 py-2.5 pr-3 pl-3.5 font-sans text-control text-fg", look.border)}>
      <StateShape state={look.shape} className={tone === "info" ? "[animation:none]" : undefined} />
      <div className="min-w-0 flex-1 wrap-anywhere">
        <b className="font-semibold">{title}</b>{children != null && <> <span className="text-dim">{children}</span></>}
      </div>
      {action && <div className="flex flex-none items-center gap-2">{action}</div>}
    </div>
  );
}
