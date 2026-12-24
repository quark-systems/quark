// J5: the inbox. Everything waiting on you across every project, everything running, and what just
// failed or finished, settled from one place. With a decision in the address it is the decision log
// across every project with that decision open: the project Decisions screen with no project.
import { useState } from "react";
import { InboxFilter, inboxSummary, matches } from "../agentInbox";
import { InboxLanes, useInbox } from "../components/inbox/AgentInbox";
import { onCluster } from "../cloud";
import { scopedKey } from "../connections";
import { href } from "../nav";
import { useStore } from "../store";
import { FilterChip, SegmentedControl } from "../ui";
import { WaitingForQuark } from "../ui/QuarkLoader";
import { Decisions } from "./Decisions";

type Layout = "board" | "list";
const layoutKey = () => scopedKey("inbox.layout");
function savedLayout(): Layout {
  try { return localStorage.getItem(layoutKey()) === "list" ? "list" : "board"; } catch { return "board"; }
}

const FILTERS: { id: InboxFilter; label: string }[] = [
  { id: "all", label: "All" }, { id: "decision", label: "Decisions" }, { id: "prompt", label: "Worker prompts" },
  { id: "memory", label: "Memories" }, { id: "failed", label: "Failed" },
];

export function Inbox({ id }: { id?: string }) {
  return id ? <DecisionLog id={id} /> : <InboxScreen />;
}

/** Every project's decision log. */
export function DecisionLog({ id }: { id?: string }) {
  return (
    <>
      <div className="header">
        <h1>Decisions</h1>
        <span className="crumb">across all projects</span>
        <span className="spacer" />
        <a className="btn" href={href({ name: "inbox" })} data-testid="open-inbox">Inbox</a>
      </div>
      <Decisions id={id} />
    </>
  );
}

function InboxScreen() {
  const connected = useStore((s) => s.connected);
  const items = useInbox();
  const [filter, setFilter] = useState<InboxFilter>("all");
  const [layout, setLayout] = useState<Layout>(savedLayout);
  const pick = (l: Layout) => { setLayout(l); try { localStorage.setItem(layoutKey(), l); } catch { /* not remembered */ } };
  const projects = new Set(items.filter((i) => i.lane !== "done").map((i) => i.projectId)).size;
  return (
    <>
      <div className="header">
        <h1>Inbox</h1>
        <span className="crumb" data-testid="inbox-summary">{inboxSummary(items, projects)}</span>
        <span className="spacer" />
        <SegmentedControl label="Layout" value={layout} onChange={pick} testid="inbox-layout" segments={[{ value: "board", label: "Board" }, { value: "list", label: "List" }]} />
        <a className="btn" href={href({ name: "decisionlog" })} data-testid="open-decision-log">Decision log</a>
      </div>
      <div className="screen scroll">
        <div className={"flex flex-col gap-4 px-6 py-5 " + (layout === "list" ? "mx-auto max-w-[760px]" : "")} data-testid="inbox">
          <div className="flex flex-wrap gap-1.5" role="group" aria-label="Show">
            {FILTERS.map((f) => <FilterChip key={f.id} label={f.label} selected={filter === f.id} testid={`inbox-filter-${f.id}`}
              count={f.id === "all" ? undefined : items.filter((i) => matches(i, f.id)).length} onClick={() => setFilter(f.id)} />)}
          </div>
          {!connected && !items.length ? <WaitingForQuark cluster={onCluster()} /> : <InboxLanes items={items} filter={filter} layout={layout} named />}
        </div>
      </div>
    </>
  );
}
