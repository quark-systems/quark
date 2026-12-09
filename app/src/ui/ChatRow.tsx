// One side chat in a list: the mark of what it is about, its title, its last line, when, and an
// unread mark (a diamond with a label, not color alone).
import React from "react";
import { cx } from "./cx";
import { Icon, type IconName } from "./Icon";

export type ChatAnchorKind = "decision" | "issue" | "pull-request" | "worker" | "artifact";

const MARK: Record<ChatAnchorKind | "standalone", { icon: IconName; cls: string }> = {
  decision: { icon: "decision", cls: "bg-violet/15 text-violet" },
  issue: { icon: "list", cls: "bg-yellow/15 text-yellow" },
  "pull-request": { icon: "pull-request", cls: "bg-green/15 text-green" },
  worker: { icon: "worker", cls: "bg-blue/15 text-blue" },
  artifact: { icon: "doc", cls: "bg-yellow/15 text-yellow" },
  standalone: { icon: "side-chat", cls: "bg-violet/15 text-violet" },
};

export function ChatRow({ anchor, title, last, when, unread, selected, href, onClick, testid = "chat-row" }: {
  anchor?: ChatAnchorKind | null; title: React.ReactNode; last?: React.ReactNode; when?: React.ReactNode;
  unread?: boolean; selected?: boolean; href: string; onClick?: (e: React.MouseEvent) => void; testid?: string;
}) {
  const m = MARK[anchor ?? "standalone"] ?? MARK.standalone;
  return (
    <a href={href} onClick={onClick} aria-current={selected ? "true" : undefined} data-testid={testid}
      className={cx("grid min-h-11 grid-cols-[24px_minmax(0,1fr)_auto_8px] items-center gap-2 rounded-m px-2 py-1 text-fg no-underline",
        "hover:bg-surface-2 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent", selected && "bg-selection-strong")}>
      <span className={cx("inline-flex size-6 items-center justify-center rounded-s", m.cls)} aria-hidden="true"><Icon name={m.icon} size={14} /></span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-m font-medium">{title}</span>
        {last && <span className="truncate text-s text-dim">{last}</span>}
      </span>
      {when ? <span className="font-mono text-xs text-dim">{when}</span> : <span />}
      {unread ? <span className="ui-unread" role="img" aria-label="Unread reply" data-testid={`${testid}-unread`} /> : <span aria-hidden="true" />}
    </a>
  );
}
