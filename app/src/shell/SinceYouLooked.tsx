// The Agents tab's project panel views: Needs you, PRs, and Activity (what changed since you last
// looked, then the project's whole run as a timeline). They only read: the Overview tab marks things read.
import { useEffect, useMemo, useState } from "react";
import { api, OverviewDigest } from "../api";
import { href } from "../nav";
import { useStore } from "../store";
import { ago } from "../util";
import { SectionLabel, StatusDot } from "../ui";
import { lastSeen, summarize } from "../screens/dashboard/summary";
import { InboxLanes, useInbox } from "../components/inbox/AgentInbox";
import { CommandButton } from "../components/CoordinatorCommand";
import { ActivityFeed } from "./ActivityFeed";

/** What needs you in this project: open decisions, prompts, memories, failed checks, stuck and failed workers. */
export function useNeedsYou(pid: string) {
  const items = useInbox(pid);
  return useMemo(() => items.filter((i) => i.lane === "needs" || i.lane === "failed"), [items]);
}

/** This project's open and draft PRs, newest first. */
export function useOpenPrs(pid: string) {
  const prs = useStore((s) => s.pullRequests);
  return useMemo(() => Object.values(prs).filter((p) => p.project_id === pid && (p.state === "open" || p.state === "draft"))
    .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? "")), [prs, pid]);
}

/** The project panel's Needs you tab. */
export function NeedsYouPanel({ project: pid }: { project: string }) {
  const mine = useNeedsYou(pid);
  return (
    <div className="since" data-testid="panel-needs">
      <InboxLanes items={mine} layout="list" only="needs-you" />
    </div>
  );
}

/** The project panel's PRs tab. */
export function OpenPrsPanel({ project: pid }: { project: string }) {
  const open = useOpenPrs(pid);
  return (
    <div className="since" data-testid="panel-prs">
      <section>
        <SectionLabel right={<a href={href({ name: "pulls", project: pid })}>All</a>}>Open PRs</SectionLabel>
        {open.length ? open.map((p) => (
          <a key={p.id} className="since-item" href={href({ name: "pulls", project: pid, id: p.id })}>
            <StatusDot tone={p.checks_state === "failing" ? "failed" : p.checks_state === "passing" ? "ready" : p.checks_state === "cancelled" ? "idle" : "busy"} />
            <span className="since-title">{p.title ?? `${p.repo}#${p.number}`}</span><span className="since-kind">#{p.number}</span>
          </a>
        )) : <p className="since-none">No open PRs.</p>}
      </section>
    </div>
  );
}

/** The project panel's Activity tab: a line on what changed since you looked, then the project's whole
 * run as one timeline (ActivityFeed). */
export function ActivityPanel({ project: pid }: { project: string }) {
  const connected = useStore((s) => s.connected);
  const [digest, setDigest] = useState<OverviewDigest | null>(null);
  const seen = lastSeen(pid);

  useEffect(() => {
    let live = true;
    api.projectOverview(pid, seen ?? 0).then((o) => { if (live) setDigest(o.digest ?? null); }).catch(() => { if (live) setDigest(null); });
    return () => { live = false; };
  }, [pid, seen, connected]);

  return (
    <div className="since activity-panel" aria-label="Activity" data-testid="since-you-looked">
      <section>
        <SectionLabel right={<CommandButton cid={pid} command="catch_up" />}>
          {!digest ? "Since you looked" : seen === null ? "Since the log began" : `Since you looked · ${ago(digest.from)}`}
        </SectionLabel>
        {digest && <p className="since-summary" data-testid="since-summary">{summarize(digest)} <a href={href({ name: "overview", project: pid })}>Overview</a></p>}
      </section>
      <ActivityFeed project={pid} />
    </div>
  );
}
