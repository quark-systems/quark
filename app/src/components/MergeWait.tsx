import React from "react";
import type { PullRequest } from "../api";
import { mergeWaitText } from "../prs";
import { Banner } from "../ui";

/** Why automatic merging waits, on a pull request's page. Goes when the wait ends. */
export function MergeWaitNote({ pr }: { pr: PullRequest }) {
  const text = mergeWaitText(pr);
  if (!text) return null;
  return (
    <div className="px-3 pt-2" data-testid="pr-merge-wait-note">
      <Banner tone="warn" title="Automatic merging is waiting">{text}</Banner>
    </div>
  );
}

/** The same wait, one truncated line in a pull request's row; full text on hover. */
export function MergeWaitRow({ pr }: { pr: PullRequest }) {
  const text = mergeWaitText(pr);
  if (!text) return null;
  return <div className="pr-wait ellipsis" title={text} data-testid="pr-merge-wait">{text}</div>;
}
