// One alarm in a list: its state (needs you, repairing, watching, repaired), what is wrong in a
// sentence, where (org › person › host), who was told, and how long. The whole row opens its detail.
import React from "react";
import { cx } from "./cx";
import { Icon } from "./Icon";
import { StatePill, type PillState } from "./StatePill";

export type AlarmState = "needs" | "busy" | "warn" | "done";
const WORD: Record<AlarmState, string> = { needs: "Needs you", busy: "Repairing", warn: "Watching", done: "Repaired" };

export function AlarmRow({ state, label, title, where, note, since, selected, onOpen, testid }: {
  state: AlarmState;
  /** Overrides the state's word: "Quarantined". */
  label?: string;
  /** What is wrong, as a sentence: "worker-host-1 is stuck going to sleep". */
  title: string;
  /** Where, from the org down: "Northwind › Sam Rivera · worker-host-1". */
  where?: React.ReactNode;
  /** Who was told what, or when it comes to you. */
  note?: React.ReactNode;
  /** "for 25m", "Yesterday 18:02". */
  since?: string;
  selected?: boolean;
  onOpen?: () => void;
  testid?: string;
}) {
  const body = (
    <>
      <span className="w-[108px] flex-none pt-px"><StatePill state={state as PillState} label={label ?? WORD[state]} /></span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="font-semibold text-fg wrap-anywhere">{title}</span>
        {where && <span className="text-s text-dim wrap-anywhere">{where}</span>}
        {note && <span className="text-s text-dim wrap-anywhere">{note}</span>}
      </span>
      {since && <span className="flex-none text-s whitespace-nowrap text-faint">{since}</span>}
      {onOpen && <Icon name="chevron-right" size={14} className="mt-0.5 text-faint" />}
    </>
  );
  const cls = cx("flex w-full items-start gap-3 border-0 px-4 py-3 text-left font-sans text-control text-fg",
    selected ? "bg-selection-strong" : "bg-transparent", onOpen && "cursor-pointer hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent");
  return onOpen
    ? <button type="button" className={cls} onClick={onOpen} aria-current={selected || undefined} data-testid={testid} data-state={state}>{body}</button>
    : <div className={cls} data-testid={testid} data-state={state}>{body}</div>;
}
