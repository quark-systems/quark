// An agent's reply that shows what it read: numbered source chips, cite marks in the text (`[1]`,
// drawn by BeadMarkdown's `cites`), and follow-up questions the person can tap. Actions go in a
// SuggestionCard passed as `after`; quoted content from agents is evidence, never Quark's voice.
import React from "react";
import { cx } from "./cx";
import { showFullTextWhenCut } from "./Fit";

export interface CiteSource { title: string; meta?: string | null; href?: string }

/** A numbered mark pointing at a source. */
export function Cite({ n, href }: { n: number; href?: string }) {
  return href
    ? <a href={href} className="ui-cite" aria-label={`Source ${n}`}>{n}</a>
    : <span className="ui-cite" role="note" aria-label={`Source ${n}`}>{n}</span>;
}

export function CitedAnswer({ author, when, sources = [], followUps = [], onFollowUp, after, children, className, testid }: {
  author?: React.ReactNode; when?: React.ReactNode; sources?: CiteSource[]; followUps?: string[];
  onFollowUp?: (q: string) => void; after?: React.ReactNode; children: React.ReactNode; className?: string; testid?: string;
}) {
  return (
    <div className={cx("flex flex-col gap-2 text-m text-fg", className)} data-testid={testid}>
      {author && (
        <div className="flex gap-1.5 text-s text-dim">
          <span className="font-semibold text-violet">{author}</span>{when && <span>{when}</span>}
        </div>
      )}
      {sources.length > 0 && (
        <ol className="m-0 flex list-none flex-wrap gap-1.5 p-0" aria-label="Sources" data-testid="answer-sources">
          {sources.map((s, i) => {
            // Long text: the title keeps the room and the meta gives way first (flex-shrink 100); both truncate,
            // and the full source shows on hover.
            const inner = <>
              <span className="ui-cite shrink-0" aria-hidden="true">{i + 1}</span>
              <span className="min-w-[4ch] flex-[0_1_auto] truncate">{s.title}</span>
              {s.meta && <span className="min-w-0 flex-[0_100_auto] truncate text-xs text-dim">{s.meta}</span>}
            </>;
            const full = s.meta ? `${s.title} · ${s.meta}` : s.title;
            const cls = "inline-flex h-[26px] max-w-[240px] min-w-0 items-center gap-1.5 overflow-hidden rounded-s border border-line-2 bg-surface-1 pr-2 pl-1 text-s text-fg no-underline";
            return <li key={i} className="min-w-0 max-w-full">{s.href ? <a href={s.href} title={full} className={cx(cls, "hover:border-accent")}>{inner}</a> : <span title={full} className={cls}>{inner}</span>}</li>;
          })}
        </ol>
      )}
      <div className="ui-answer-body min-w-0 wrap-anywhere">{children}</div>
      {after}
      {followUps.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {followUps.map((f, i) => (
            // A follow-up is a question to read whole, so it wraps (never truncates) inside its own border.
            <button key={i} type="button" onClick={onFollowUp ? () => onFollowUp(f) : undefined} data-testid="follow-up"
              className="min-h-7 max-w-full cursor-pointer rounded-[14px] border border-line-2 bg-transparent px-2.5 py-1 text-left text-s text-fg wrap-anywhere hover:border-accent focus-visible:outline-2 focus-visible:outline-accent">
              {f}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
