import React, { useEffect, useState } from "react";
import type { PullRequest } from "../api";
import { mergeWaitExactSince, mergeWaitSinceLabel, mergeWaitText } from "../prs";
import { Banner } from "../ui";

/** A refusal is not a wait: Quark will not try the same commits again. */
function isRefusal(pr: PullRequest): boolean {
  return pr.merge_wait?.kind === "refused";
}

/** Re-render every 30s so a wait's relative age advances on an idle page. */
function useClockTick() {
  const [, setTick] = useState(0);
  useEffect(() => {
    const id = setInterval(() => setTick((t) => t + 1), 30_000);
    return () => clearInterval(id);
  }, []);
}

/** Why automatic merging waits, on a pull request's page. Goes when the wait ends. */
export function MergeWaitNote({ pr }: { pr: PullRequest }) {
  useClockTick();
  const text = mergeWaitText(pr);
  if (!text) return null;
  const since = mergeWaitSinceLabel(pr);
  const exact = mergeWaitExactSince(pr);
  // The daemon's texts say nothing is tried; the until time, in the
  // reader's own time, is the addition.
  const body = pr.merge_wait?.kind === "rate_limited" && pr.merge_wait.until
    ? `GitHub is limiting requests. Nothing is tried until ${new Date(pr.merge_wait.until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}.`
    : pr.merge_wait?.kind === "cooldown" && pr.merge_wait.until
      ? `${text} Merges automatically at ${new Date(pr.merge_wait.until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}.`
      : text;
  return (
    <div className="px-3 pt-2" data-testid="pr-merge-wait-note" title={exact ?? undefined}>
      <Banner tone="warn" title={isRefusal(pr) ? "Quark can't merge this by itself" : "Automatic merging is waiting"}>
        {body}{since ? ` ${since}.` : ""}
      </Banner>
    </div>
  );
}

const ROW_LEAD: Record<string, string> = {
  unanswered_message: "Waiting: a message is unanswered",
  unpushed_commits: "Waiting: commits are not pushed",
  check_unknown: "Waiting: Quark could not check",
  host_unasked: "Waiting: the worker host could not be asked",
  brought_up_to_date: "Waiting: brought up to date, checking again",
  main_failing: "Waiting: the base branch is failing",
  github_unavailable: "Waiting: GitHub did not answer",
  rate_limited: "Waiting: GitHub is limiting requests",
  refused: "Quark can't merge this by itself",
  merge_error: "Waiting: something went wrong",
  cooldown: "Waiting: cooldown before merging",
  review_unanswered: "Waiting: a review comment is unanswered",
};

/** The same wait, one truncated line in a pull request's row; full text on hover. */
export function MergeWaitRow({ pr }: { pr: PullRequest }) {
  useClockTick();
  const text = mergeWaitText(pr);
  if (!text) return null;
  const since = mergeWaitSinceLabel(pr);
  const exact = mergeWaitExactSince(pr);
  const lead = pr.merge_wait?.kind ? ROW_LEAD[pr.merge_wait.kind] ?? "Waiting" : "Waiting";
  const until = pr.merge_wait?.kind === "cooldown" && pr.merge_wait.until
    ? ` Merges automatically at ${new Date(pr.merge_wait.until).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}.` : "";
  const line = `${lead} — ${text}${until}${since ? ` ${since}.` : ""}`;
  const hover = `${lead} — ${text}${until}${exact ? ` ${exact}.` : ""}`;
  return <div className="pr-wait ellipsis" title={hover} data-testid="pr-merge-wait">{line}</div>;
}
