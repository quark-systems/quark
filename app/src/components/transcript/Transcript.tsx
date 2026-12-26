// The transcript shared by the coordinator chat and the worker view: turns of a
// prompt, the agent's work folded into readable steps with edit previews, and its
// answer. Layout and interaction follow MonoCode's agent transcript
// (https://github.com/hardbeat920/monocode, MIT); the code is Quark's own.
import React, { useMemo, useRef, useState } from "react";
import type { CoordinatorCommand, TranscriptItem } from "../../api";
import { neutralCommandLabel, TranscriptContext, TranscriptSettings } from "./context";
import { CompactingRow, CompactionCard, type Compacting } from "./CompactionCard";
import { compactedSince } from "./compaction";
import { useScrollAnchor } from "./hooks";
import { Icon } from "./Icon";
import { placePending, PendingPrompt } from "./pending";
import { NoticeRow } from "./NoticeRow";
import { TurnView } from "./Turn";
import { breakLabel, groupTurns } from "./turns";
import "./transcript.css";

const NONE: PendingPrompt[] = [];

/** Turns rendered at first, and added each time the reader asks for earlier ones. */
export const TURN_PAGE = 40;

export interface TranscriptProps {
  items: TranscriptItem[];
  /** Who the agent is, for the live line: "coordinator" or "worker". */
  agent: string;
  /** Show the workers the agent started and the questions it asked as cards (the coordinator chat). */
  actions?: boolean;
  /** The Project whose coordinator this is: its questions show as decision cards answered in place. */
  project?: string;
  /** Shown after the turns. */
  children?: React.ReactNode;
  /** Messages sent but not yet in the log, each shown where it was sent. */
  pending?: PendingPrompt[];
  empty?: React.ReactNode;
  testId?: string;
  className?: string;
  /** A command's name in the Project's persona, for command cards. */
  commandLabel?: (c: CoordinatorCommand) => string;
  /** The last entry when the user pressed Stop; see `groupTurns`. */
  stoppedThrough?: number;
  /** A compaction under way, shown busy at the end of the conversation until its card arrives. */
  compacting?: Compacting | null;
}

/**
 * Give it a `key` per source (task or coordinator), so paging and the entries that
 * count as new start over when the source changes.
 */
export function Transcript({ items, agent, actions = false, project, children, empty, testId, className, commandLabel = neutralCommandLabel, stoppedThrough, pending = NONE, compacting }: TranscriptProps) {
  const placed = useMemo(() => placePending([...items].sort((a, b) => a.id - b.id), pending), [items, pending]);
  const turns = useMemo(() => {
    const t = groupTurns(placed.items, stoppedThrough);
    // A message the log has not recorded yet does not make the agent look busy.
    const last = t[t.length - 1];
    if (last?.prompt && placed.notes.has(last.prompt.id) && !last.parts.length) last.live = false;
    return t;
  }, [placed, stoppedThrough]);
  // The compaction's card arrived before the daemon said it was done: the card says it.
  const compactingShown = compacting && !turns.some((t) => t.compaction && compactedSince(t.compaction.ts, compacting.since)) ? compacting : null;
  const { ref, onScroll, unseen, jump, holdPosition } = useScrollAnchor<HTMLDivElement>(placed.items.length + (compactingShown ? 1 : 0));

  // The first turn shown is fixed at the first load, so turns arriving later are
  // added below rather than pushing earlier ones out of view.
  const firstLoad = useRef<{ start: number; maxId: number } | null>(null);
  if (firstLoad.current === null && turns.length) {
    firstLoad.current = { start: Math.max(0, turns.length - TURN_PAGE), maxId: Math.max(...items.map((i) => i.id)) };
  }
  const [more, setMore] = useState(0);
  const start = Math.min(turns.length, Math.max(0, (firstLoad.current?.start ?? 0) - more));
  const shown = turns.slice(start);

  const freshAfter = firstLoad.current?.maxId ?? Infinity;
  const settings = useMemo<TranscriptSettings>(() => ({ agent, actions, project, freshAfter, commandLabel, pendingNotes: placed.notes }),
    [agent, actions, project, freshAfter, commandLabel, placed.notes]);

  const showEarlier = () => {
    holdPosition();
    setMore((m) => m + TURN_PAGE);
  };

  return (
    <TranscriptContext.Provider value={settings}>
      <div className={"tx " + (className ?? "")} ref={ref} onScroll={onScroll} data-testid={testId}>
        {start > 0 && (
          <button className="tx-earlier" onClick={showEarlier}>
            Show {Math.min(start, TURN_PAGE)} earlier {Math.min(start, TURN_PAGE) === 1 ? "turn" : "turns"}
          </button>
        )}
        {shown.map((t, i) => {
          const prev = shown[i - 1];
          const label = prev ? breakLabel(t.startedAt, prev.endedAt ?? prev.startedAt) : null;
          return (
            <React.Fragment key={t.key}>
              {label && <div className="tx-break" role="separator"><span>{label}</span></div>}
              {t.compaction
                ? <CompactionCard compaction={t.compaction} summary={t.summary} />
                : t.notice
                  ? <NoticeRow notice={t.notice} />
                  : <TurnView turn={t} />}
            </React.Fragment>
          );
        })}
        {compactingShown && <CompactingRow compacting={compactingShown} />}
        {children}
        {!turns.length && !compactingShown && !React.Children.toArray(children).length && empty}
        {unseen && (
          <button className="tx-jump" onClick={jump}>
            <Icon kind="arrow-down" /> New activity
          </button>
        )}
      </div>
    </TranscriptContext.Provider>
  );
}

