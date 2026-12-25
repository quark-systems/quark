// The review loop's rounds on a PR: Quark's verdict on each head, newest first, for the side panel.
import React, { useState } from "react";
import type { PullRequest, ReviewRound } from "../api";
import { ago } from "../util";
import { externalLink } from "../links";
import { evidenceOutcome, GATE_LABEL } from "../prs";

/** Rounds shown before "Show all": the latest says where the PR stands. */
const SHOWN = 3;

const WORD: Record<ReviewRound["state"], string> = { running: "running", passed: "passed", failed: "failed", error: "could not run" };

export function RoundsPanel({ pr }: { pr: PullRequest }) {
  const [all, setAll] = useState(false);
  const rounds = [...(pr.rounds ?? [])].reverse();
  if (!rounds.length) return null;
  return (
    <>
      <div className="panel-head">Review loop</div>
      <div className="evidence-summary" data-testid="pr-rounds">
        {(all ? rounds : rounds.slice(0, SHOWN)).map((r, i) => <Round key={r.id} r={r} open={i === 0} current={r.head_sha === pr.head_sha} />)}
        {!all && rounds.length > SHOWN && (
          <div className="side-note"><button className="link" onClick={() => setAll(true)}>Show all {rounds.length}</button></div>
        )}
      </div>
    </>
  );
}

function Round({ r, open, current }: { r: ReviewRound; open: boolean; current: boolean }) {
  const o = evidenceOutcome(r.state);
  return (
    <div data-testid="pr-round">
      <div className="check-row">
        <span className={"pr-glyph " + o.cls}>{o.glyph}</span>
        <span className="ellipsis">Round {r.number} {WORD[r.state]}</span>
        <span className="faint small-text">
          <span className="mono" title={r.head_sha}>{r.head_sha.slice(0, 7)}</span> · {ago(r.completed_at ?? r.started_at)}
        </span>
        {r.report_url && <a className="small-text" {...externalLink(r.report_url)}>Report</a>}
      </div>
      {open && (
        <div className="flex flex-col gap-1 pb-2 pl-9 pr-3 font-sans text-s">
          {!current && <span className="text-dim">For an older commit.</span>}
          {r.carried && <span className="text-dim">This commit only rebases the change that passed.</span>}
          {r.error && <span className="break-words text-red">{r.error}</span>}
          {r.stages.map((s) => {
            const so = evidenceOutcome(s.state);
            return (
              <span key={s.kind} className="break-words">
                <span className={so.cls === "red" ? "text-red" : "text-fg"}>{GATE_LABEL[s.kind] ?? s.kind} {so.label}</span>
                {s.state !== "passed" && s.summary && <span className="text-dim">: {s.summary}</span>}
              </span>
            );
          })}
        </div>
      )}
    </div>
  );
}
