// Where the harness compacted the conversation: who did it and at what size, and the summary
// it carried forward, folded away until asked for and browsable by section.
import { memo, useMemo, useState } from "react";
import type { CompactionPhase, TranscriptItem } from "../../api";
import { BeadMarkdown } from "../../ui/BeadText";
import { compactionFacts, summarySections } from "./compaction";
import { rise, useTranscript } from "./context";
import { useCopy, useElapsed } from "./hooks";
import { duration } from "./turns";
import { Icon } from "./Icon";

export const CompactionCard = memo(function CompactionCard({ compaction, summary }: { compaction: TranscriptItem; summary?: TranscriptItem }) {
  const { freshAfter, project } = useTranscript();
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState(0);
  const { copied, copy } = useCopy();
  const sections = useMemo(() => (summary ? summarySections(summary.text) : []), [summary]);
  const facts = compactionFacts(compaction.compaction);
  const at = compaction.ts ? new Date(compaction.ts) : null;
  const when = at && !Number.isNaN(at.getTime()) ? at : null;
  const shown = sections[Math.min(tab, sections.length - 1)];
  const bodyId = `tx-compaction-${compaction.id}`;
  return (
    <div className={"tx-compact" + rise(compaction.id, freshAfter)} role="group" aria-label="Conversation compacted" data-testid="transcript-compaction">
      <div className="tx-compact-head">
        <span className="tx-compact-mark" aria-hidden="true"><Icon kind="compact" /></span>
        <div className="tx-compact-body">
          <div className="tx-compact-title">
            <span>Conversation compacted</span>
            {when && <time dateTime={compaction.ts!} title={when.toLocaleString()}>{when.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}</time>}
          </div>
          <div className="tx-compact-facts" data-testid="compaction-facts">
            {facts.length ? facts.join(" · ") : compaction.text}
            {". "}What came before is now {summary ? "this summary" : "a summary"}.
          </div>
        </div>
        {summary && (
          <button type="button" className="tx-compact-toggle" aria-expanded={open} aria-controls={bodyId} onClick={() => setOpen(!open)} data-testid="compaction-toggle">
            {open ? "Hide summary" : "Show summary"}
            <Icon kind={open ? "chevron-down" : "chevron-right"} />
          </button>
        )}
      </div>
      {summary && open && shown && (
        <div className="tx-compact-summary" id={bodyId}>
          <div className="tx-compact-bar">
            {sections.length > 1 && (
              <div className="tx-compact-tabs" role="tablist" aria-label="Summary sections">
                {sections.map((s, i) => (
                  <button key={i} type="button" role="tab" aria-selected={s === shown} title={s.title}
                    className="tx-compact-tab" onClick={() => setTab(i)} data-testid="compaction-section">
                    {s.label}
                  </button>
                ))}
              </div>
            )}
            <button type="button" className="tx-compact-copy" onClick={() => copy(summary.text)} title="Copy the whole summary">
              <Icon kind={copied ? "check" : "copy"} />{copied ? "Copied" : "Copy"}
            </button>
          </div>
          <div className="tx-compact-section" role={sections.length > 1 ? "tabpanel" : undefined} data-testid="compaction-section-body">
            {shown.title !== shown.label && <div className="tx-compact-section-title">{shown.title}</div>}
            <BeadMarkdown className="md" text={shown.body || "_Empty._"} project={project} />
          </div>
          {summary.truncated && <div className="tx-meta">The summary was cut to the daemon's size limit.</div>}
        </div>
      )}
    </div>
  );
});

/** A compaction under way: where it is, and since when (epoch ms). */
export interface Compacting {
  phase: Exclude<CompactionPhase, "idle">;
  since?: number;
}

/**
 * The compaction Quark started, while it runs: busy like a live turn, at the end of the
 * conversation, until the harness records it and the card above takes its place.
 */
export function CompactingRow({ compacting }: { compacting: Compacting }) {
  const { agent } = useTranscript();
  const elapsed = useElapsed(compacting.since ?? undefined);
  const wrapping = compacting.phase === "wrapping_up";
  return (
    <div className="tx-compact live" role="status" aria-live="polite" data-testid="transcript-compacting">
      <div className="tx-compact-head">
        <span className="tx-compact-mark" aria-hidden="true"><span className="spinner" /></span>
        <div className="tx-compact-body">
          <div className="tx-compact-title">
            <span className="shimmer">{wrapping ? "Wrapping up before compacting" : "Compacting the conversation"}</span>
            {elapsed !== undefined && <span className="tx-compact-elapsed">{duration(elapsed)}</span>}
          </div>
          <div className="tx-compact-facts">
            {wrapping
              ? `The ${agent} saves what it learned, then its conversation is replaced with a summary.`
              : `The ${agent}'s conversation is being replaced with a summary. Messages you send wait until it is done.`}
          </div>
        </div>
      </div>
    </div>
  );
}
