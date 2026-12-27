// The review loop's rounds on a PR: Quark's verdict on each head, newest first, for the side panel.
import React, { useState } from "react";
import type { PullRequest, ReviewRound, RoundReview, RoundVerification } from "../api";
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
          {r.verifications?.map((v) => <Verification key={v.skill} v={v} project={project} />)}
        </div>
      )}
    </div>
  );
}

const agentName = (a: { harness?: string | null; model?: string | null }) => [a.harness, a.model].filter(Boolean).join(" · ") || "another agent";

const FEATURE_RANK: Partial<Record<string, number>> = { failed: 0, skipped: 1 };

/** Who uses or used the app, and the features they tried: the broken ones first. */
function Verification({ v, project }: { v: RoundVerification; project: string }) {
  const features = [...v.features].sort((a, b) => (FEATURE_RANK[a.state] ?? 2) - (FEATURE_RANK[b.state] ?? 2));
  return (
    <div className="flex min-w-0 flex-col gap-1" data-testid="round-verification">
      <span className="break-words text-dim">
        {v.summary == null ? `Trying ${v.surface ?? "the app"}: ` : v.surface ? `${v.surface} tried by ` : "Tried by "}
        {v.task_id ? <a href={href({ name: "task", id: v.task_id })}>{agentName(v)}</a> : agentName(v)}
      </span>
      {features.length > 0 && (
        <ul className="m-0 flex list-none flex-col gap-1 p-0">
          {features.map((f, i) => (
            <li key={i} className="line-clamp-4 wrap-anywhere" title={f.note ?? undefined}>
              <span className={f.state === "failed" ? "text-red" : "text-dim"}>{f.state === "failed" ? "Failed" : f.state === "skipped" ? "Not tried" : "Passed"}</span>
              <span className="text-fg"> {f.name}</span>
              {f.state !== "passed" && f.note && <span className="text-dim">: <BeadText text={f.note} project={project} link /></span>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** Who reviews or reviewed, and what they found: the blocking findings first. */
function Review({ r, project }: { r: RoundReview; project: string }) {
  const findings = [...r.findings].sort((a, b) => Number(b.severity === "blocking") - Number(a.severity === "blocking"));
  const who = agentName(r);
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
