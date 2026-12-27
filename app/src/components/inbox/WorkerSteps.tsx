// The last few things a worker reported, as a Trail, read from the project's activity when a card is
// opened: enough to answer its question without opening the worker.
import { useEffect, useState } from "react";
import { ActivityEntry, api, NotAvailable } from "../../api";
import { ago } from "../../util";
import { Fit, Trail, type PillState } from "../../ui";
import { BeadText } from "../../ui/BeadText";

const SHOWN = 4;

/** What `taskId` did last, oldest first: its own entries, and the ones about it. */
export function lastSteps(entries: ActivityEntry[], taskId: string, max = SHOWN): ActivityEntry[] {
  return entries.filter((e) => e.actor.task_id === taskId || (e.refs ?? []).some((r) => r.kind === "task" && r.id === taskId))
    .sort((a, b) => a.seq - b.seq).slice(-max);
}

const STATE: Record<ActivityEntry["status"], PillState> = { info: "idle", running: "idle", ok: "done", failed: "failed", needs_you: "needs" };

export function WorkerSteps({ project, taskId }: { project: string; taskId: string }) {
  const [steps, setSteps] = useState<ActivityEntry[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.projectActivity(project, { limit: 500 }).then((p) => { if (live) setSteps(lastSteps(p.entries, taskId)); })
      .catch((e) => { if (live) setProblem(e instanceof NotAvailable ? "This version of Quark has no activity timeline yet." : "Couldn't read what it did."); });
    return () => { live = false; };
  }, [project, taskId]);
  if (problem) return <p className="m-0 text-s text-dim">{problem}</p>;
  if (!steps) return <p className="m-0 text-s text-dim">Loading…</p>;
  if (!steps.length) return <p className="m-0 text-s text-dim">Nothing reported lately.</p>;
  return <Trail label="Last steps" testid="worker-steps" steps={steps.map((e) => ({
    state: STATE[e.status], title: <Fit as="div" lines={2}><BeadText text={e.text} project={project} /></Fit>, when: ago(e.at),
  }))} />;
}
