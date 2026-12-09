// An agent's reply that shows what it read: numbered source chips, cite marks in the text (`[1]`,
// drawn by BeadMarkdown's `cites`), and follow-up questions the person can tap. Actions go in a
// SuggestionCard passed as `after`; quoted content from agents is evidence, never Quark's voice.
import React from "react";
import { cx } from "./cx";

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
            const inner = <>
              <span className="ui-cite" aria-hidden="true">{i + 1}</span>
              <span className="truncate">{s.title}</span>
              {s.meta && <span className="whitespace-nowrap text-xs text-dim">{s.meta}</span>}
            </>;
            const cls = "inline-flex h-[26px] max-w-[240px] items-center gap-1.5 rounded-s border border-line-2 bg-surface-1 pr-2 pl-1 text-s text-fg no-underline";
            return <li key={i}>{s.href ? <a href={s.href} className={cx(cls, "hover:border-accent")}>{inner}</a> : <span className={cls}>{inner}</span>}</li>;
          })}
        </ol>
      )}
      <div className="ui-answer-body">{children}</div>
      {after}
      {followUps.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {followUps.map((f, i) => (
            <button key={i} type="button" onClick={onFollowUp ? () => onFollowUp(f) : undefined} data-testid="follow-up"
              className="h-7 cursor-pointer rounded-full border border-line-2 bg-transparent px-2.5 text-s text-fg hover:border-accent focus-visible:outline-2 focus-visible:outline-accent">
              {f}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
