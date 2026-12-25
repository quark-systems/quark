// The review loop's rounds on a PR: Quark's verdict on each head, newest first, for the side panel.
import React, { useState } from "react";
import type { PullRequest, ReviewRound, RoundReview } from "../api";
import { ago } from "../util";
import { externalLink } from "../links";
import { href } from "../nav";
import { evidenceOutcome, GATE_LABEL } from "../prs";
import { BeadText } from "../ui/BeadText";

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
        {(all ? rounds : rounds.slice(0, SHOWN)).map((r, i) => <Round key={r.id} r={r} project={pr.project_id} open={i === 0} current={r.head_sha === pr.head_sha} />)}
        {!all && rounds.length > SHOWN && (
          <div className="side-note"><button className="link" onClick={() => setAll(true)}>Show all {rounds.length}</button></div>
        )}
      </div>
    </>
  );
}

function Round({ r, project, open, current }: { r: ReviewRound; project: string; open: boolean; current: boolean }) {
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
          {r.carried && <span className="text-dim">This commit only rebases the change that {r.accepted_by ? "was accepted" : "passed"}.</span>}
          {r.accepted_by && <span className="break-words text-fg">Accepted as it is by {r.accepted_by}.</span>}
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
          {r.review && <Review r={r.review} project={project} />}
        </div>
      )}
    </div>
  );
}

/** Who reviews or reviewed, and what they found: the blocking findings first. */
function Review({ r, project }: { r: RoundReview; project: string }) {
  const findings = [...r.findings].sort((a, b) => Number(b.severity === "blocking") - Number(a.severity === "blocking"));
  const who = [r.harness, r.model].filter(Boolean).join(" · ") || "another agent";
  return (
    <div className="flex min-w-0 flex-col gap-1" data-testid="round-review">
      <span className="break-words text-dim">
        {r.summary ? "Reviewed by " : "Reviewing: "}
        {r.task_id ? <a href={href({ name: "task", id: r.task_id })}>{who}</a> : who}
        {r.url && <> · <a {...externalLink(r.url)}>Review</a></>}
      </span>
      {findings.length > 0 && (
        <ul className="m-0 flex list-none flex-col gap-1 p-0">
          {findings.map((f, i) => (
            <li key={i} className="line-clamp-4 wrap-anywhere" title={f.message}>
              <span className={f.severity === "blocking" ? "text-red" : "text-dim"}>{f.severity === "blocking" ? "Blocking" : "Suggestion"}</span>
              {f.path && <span className="font-mono text-dim"> {f.path}{f.line ? `:${f.line}` : ""}</span>}
              <span className="text-fg">: <BeadText text={f.message} project={project} link /></span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
