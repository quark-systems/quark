// Starts or opens a side chat about the thing on screen. With `count`, it opens the latest side chat
// about it. It replaces every "Ask the coordinator" box outside the Agents tab.
import React from "react";
import { buttonClass } from "./button";
import { cx } from "./cx";
import { Icon } from "./Icon";

export function DiscussButton({ count = 0, label = "Discuss", onClick, disabled, className, testid = "discuss" }: {
  count?: number; label?: string; onClick?: () => void; disabled?: boolean; className?: string; testid?: string;
}) {
  return (
    <button type="button" onClick={onClick} disabled={disabled} data-testid={testid}
      aria-label={count ? `${label}, ${count} side chat${count === 1 ? "" : "s"}` : label}
      title={count ? "Open the side chat about this" : "Start a side chat about this, beside the coordinator"}
      className={buttonClass("secondary", cx("gap-1.5", className))}>
      <Icon name="side-chat" size={14} className="text-violet" />{label}
      {count > 0 && <span className="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-full bg-violet/20 px-1 text-xs text-fg" aria-hidden="true">{count}</span>}
    </button>
  );
}
