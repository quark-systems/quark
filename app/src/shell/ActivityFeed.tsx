// The project panel's Activity tab: the project's whole run as one timeline. What people said and
// what the coordinator thought, did and replied; workers branching off and rejoining; PRs opening,
// updating and merging; decisions, memories, issues and artifacts. A decision or memory that still
// waits on you is answered right here, the same card the coordinator's chat shows, and the open ones
// stay pinned above the timeline until they are answered.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ActivityEntry, ActivityKind, ActivityRef, api, Decision, MemoryProposal, NotAvailable, Task } from "../api";
import { href } from "../nav";
import { upsertMemoryProposal, useStore } from "../store";
import { errText, savedUser } from "../util";
import { Discuss } from "../components/sidechat/ChatsPanel";
import {
  ActivityChip, ActivityDot, ActivityLog, ActivityLogItem, BeadMarkdown, BeadText, Button, CoordinatorMark, DecisionCard,
  railFor, SegmentedControl,
} from "../ui";

export type ActivityFilter = "all" | "talk" | "work" | "changes" | "needs";

const KIND_WORD: Record<ActivityKind, string> = {
  message: "message", reply: "reply", thinking: "reasoning", orchestration: "action",
  task_started: "start", task_report: "report", task_done: "done", task_failed: "result", task_blocked: "blocked", task_cancelled: "stopped",
  decision_opened: "decision", decision_answered: "answer",
  pr_opened: "PR", pr_updated: "PR", pr_merged: "PR", pr_closed: "PR", checks_failed: "checks", checks_passed: "checks",
  memory_proposed: "memory", memory_decided: "memory", issue_created: "issue", issue_closed: "issue",
  artifact_published: "artifact", artifact_updated: "artifact", notice: "update",
};

const TALK = new Set<ActivityKind>(["message", "reply", "thinking", "orchestration"]);
const WORK = new Set<ActivityKind>(["task_started", "task_report", "task_done", "task_failed", "task_blocked", "task_cancelled"]);

/** Whether `e` shows under `filter`. */
export function shows(e: ActivityEntry, filter: ActivityFilter, open: (r: ActivityRef) => boolean): boolean {
  switch (filter) {
    case "all": return true;
    case "talk": return TALK.has(e.kind) || e.kind.startsWith("decision");
    case "work": return WORK.has(e.kind) || e.actor.kind === "worker";
    case "changes": return !TALK.has(e.kind) && !WORK.has(e.kind);
    case "needs": return (e.refs ?? []).some(open);
  }
}

const PAGE = 150;

/** The project's timeline, oldest first, kept current as events arrive. */
export function useProjectActivity(pid: string) {
  const [entries, setEntries] = useState<ActivityEntry[]>([]);
  const [more, setMore] = useState(false);
  const [state, setState] = useState<"loading" | "ok" | "unavailable" | "error">("loading");
  const head = useRef<number | null>(null);
  const lastSeq = useStore((s) => s.lastSeq);

  useEffect(() => {
    let live = true;
    setEntries([]); setMore(false); setState("loading"); head.current = null;
    api.projectActivity(pid, { limit: PAGE }).then((p) => {
      if (!live) return;
      head.current = p.head; setEntries([...p.entries].reverse()); setMore(p.more); setState("ok");
    }).catch((e) => { if (live) setState(e instanceof NotAvailable ? "unavailable" : "error"); });
    return () => { live = false; };
  }, [pid]);

  // New events: fetch what came after the head, at most every 1.5s.
  useEffect(() => {
    if (head.current === null || lastSeq <= head.current) return;
    const t = setTimeout(() => {
      const after = head.current;
      if (after === null) return;
      api.projectActivity(pid, { after, limit: 500 }).then((p) => {
        head.current = Math.max(p.head, after);
        if (!p.entries.length) return;
        setEntries((cur) => {
          const seen = new Set(cur.map((e) => e.seq));
          return [...cur, ...[...p.entries].reverse().filter((e) => !seen.has(e.seq))];
        });
      }).catch(() => {});
    }, 1500);
    return () => clearTimeout(t);
  }, [pid, lastSeq]);

  const older = useCallback(async () => {
    const first = entries[0];
    if (!first) return;
    const p = await api.projectActivity(pid, { before: first.seq, limit: PAGE });
    setEntries((cur) => [...[...p.entries].reverse(), ...cur]);
    setMore(p.more);
  }, [pid, entries]);

  return { entries, more, state, older };
}

function isOpen(r: ActivityRef, decisions: Record<string, Decision>, memories: Record<string, MemoryProposal>): boolean {
  if (r.kind === "decision") return decisions[r.id]?.state === "open";
  if (r.kind === "memory") return ["proposed", "triage"].includes(memories[r.id]?.state ?? "");
  return false;
}

function refHref(pid: string, r: ActivityRef, tasks: Record<string, Task>): string | undefined {
  switch (r.kind) {
    case "task": return tasks[r.id] ? href({ name: "task", id: r.id }) : undefined;
    case "pull_request": return r.id.startsWith("http") ? r.url ?? undefined : href({ name: "pulls", project: pid, id: r.id });
    case "decision": return href({ name: "decisions", project: pid, id: r.id });
    case "memory": return href({ name: "memory", project: pid, id: r.id });
    case "issue": return href({ name: "issues", project: pid, id: r.id });
    case "artifact": return href({ name: "library", project: pid });
  }
}

function Who({ e }: { e: ActivityEntry }) {
  const a = e.actor;
  if (a.kind === "coordinator") return <span className="inline-flex items-center gap-1.5"><CoordinatorMark size={16} /><span className="text-fg">Coordinator</span></span>;
  if (a.kind === "person") {
    const name = a.name || savedUser() || "You";
    return <span className="inline-flex items-center gap-1.5">
      <span aria-hidden="true" className="inline-flex size-4 items-center justify-center rounded-full bg-fg text-[9px] font-bold text-bg">{name.slice(0, 1).toUpperCase()}</span>
      <span className="text-fg">{name}</span>
    </span>;
  }
  if (a.kind === "worker") {
    return <span className="inline-flex min-w-0 items-center gap-1.5">
      <span aria-hidden="true" className="inline-flex size-4 flex-none items-center justify-center rounded-[4px] bg-surface-3 text-[9px] font-bold text-dim">W</span>
      <span className="truncate text-fg">{a.name ?? "Worker"}</span>
    </span>;
  }
  return <span className="text-fg">Quark</span>;
}

/** A memory waiting on you: keep it, discard it, or open it in Memory to edit or file it. */
export function MemoryCard({ m }: { m: MemoryProposal }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const decide = async (keep: boolean) => {
    if (busy) return;
    setBusy(true); setErr(null);
    const by = savedUser().trim() || null;
    try {
      upsertMemoryProposal(keep
        ? await api.acceptMemoryProposal(m.project_id, m.id, { decided_by: by })
        : await api.rejectMemoryProposal(m.project_id, m.id, { decided_by: by }));
    } catch (e) {
      setErr(e instanceof NotAvailable ? "This version of Quark can't decide memories here." : errText(e));
      setBusy(false);
    }
  };
  const verb = m.change === "forget" ? "Forget" : m.change === "revise" ? "Revise to" : "Remember";
  return (
    <div className="flex flex-col gap-2 rounded-m border border-line-2 bg-surface-2 px-3 py-2.5" data-testid="activity-memory">
      <div className="text-m text-fg"><span className="text-dim">{verb}: </span><BeadMarkdown inline text={m.text} project={m.project_id} /></div>
      {m.reason && <div className="text-s text-dim">{m.reason}</div>}
      <div className="flex flex-wrap gap-2">
        <Button kind="primary" disabled={busy} onClick={() => decide(true)}>{m.change === "forget" ? "Forget it" : "Keep it"}</Button>
        <Button disabled={busy} onClick={() => decide(false)}>Discard</Button>
        <a className="self-center text-s" href={href({ name: "memory", project: m.project_id, id: m.id })}>Edit or file as an issue</a>
      </div>
      {err && <p className="text-s text-danger-fg" role="alert">{err}</p>}
    </div>
  );
}

function dayLabel(at: string): string {
  const d = new Date(at), now = new Date();
  const same = (a: Date, b: Date) => a.toDateString() === b.toDateString();
  if (same(d, now)) return "Today";
  const y = new Date(now); y.setDate(now.getDate() - 1);
  if (same(d, y)) return "Yesterday";
  return d.toLocaleDateString([], { weekday: "short", month: "short", day: "numeric" });
}

/** Log items for `entries` (oldest first), with live cards for what still waits on you. */
export function useActivityItems(pid: string, entries: ActivityEntry[], filter: ActivityFilter) {
  const tasks = useStore((s) => s.tasks);
  const decisions = useStore((s) => s.decisions);
  const memories = useStore((s) => s.memoryProposals);
  return useMemo(() => {
    const open = (r: ActivityRef) => isOpen(r, decisions, memories);
    const shown = entries.filter((e) => shows(e, filter, open));
    // Each worker's newest moment pulses while the worker still runs.
    const newest = new Map<string, number>();
    for (const e of shown) if (e.actor.task_id) newest.set(e.actor.task_id, e.seq);
    const { rows, lanes } = railFor(shown.map((e) => ({
      worker: e.actor.kind === "worker" ? e.actor.task_id : null,
      starts: e.kind === "task_started" ? e.refs?.find((r) => r.kind === "task")?.id : null,
      ends: ["task_done", "task_failed", "task_cancelled"].includes(e.kind),
    })));
    let day = "";
    const items: ActivityLogItem[] = shown.map((e, i) => {
      const refs = e.refs ?? [];
      const decisionRef = refs.find((r) => r.kind === "decision");
      const memoryRef = refs.find((r) => r.kind === "memory");
      const decision = e.kind === "decision_opened" && decisionRef ? decisions[decisionRef.id] : undefined;
      const memory = e.kind === "memory_proposed" && memoryRef ? memories[memoryRef.id] : undefined;
      const waiting = refs.some(open);
      const task = e.actor.task_id ? tasks[e.actor.task_id] : undefined;
      const running = e.status === "running" && !!task && ["running", "queued"].includes(task.state) && newest.get(task.id) === e.seq;
      const dot: ActivityDot = e.kind === "message" ? "person"
        : e.status === "failed" ? "failed"
        : e.status === "needs_you" ? (waiting ? "needs-you" : "ok")
        : running ? "running"
        : e.status === "ok" ? "ok" : "info";
      const badge = e.status === "failed" ? { label: "Failed", tone: "failed" as const }
        : running ? { label: "Running", tone: "busy" as const }
        : waiting ? { label: "Needs you", tone: "needs-you" as const }
        : undefined;
      const d = dayLabel(e.at);
      const group = d !== day ? (day = d) : undefined;
      const chips = refs.filter((r) => !(r.kind === "task" && (e.actor.task_id === r.id || e.kind === "task_started")) && !(r.kind === "decision" && decision) && !(r.kind === "memory" && memory))
        .map((r) => (
          <ActivityChip key={r.kind + r.id} href={refHref(pid, r, tasks)} title={r.label}>
            {r.kind === "issue" ? <BeadText text={r.id} project={pid} /> : r.label}
          </ActivityChip>
        ));
      const card = decision && decision.state === "open" ? <DecisionCard d={decision} size="inline" discuss={<Discuss pid={decision.project_id} anchor={{ kind: "decision", id: decision.id, title: decision.question }} />} />
        : memory && ["proposed", "triage"].includes(memory.state) ? <MemoryCard m={memory} />
        : undefined;
      return {
        key: String(e.seq) + ":" + i,
        at: e.at,
        dot,
        who: <Who e={e} />,
        kind: KIND_WORD[e.kind],
        badge,
        text: <BeadMarkdown inline link={false} text={e.text} project={pid} />,
        detail: e.detail && !card ? <BeadMarkdown text={e.detail} project={pid} /> : undefined,
        chips: chips.length ? chips : undefined,
        card,
        group,
        rail: rows[i],
      };
    });
    return { items, lanes };
  }, [pid, entries, filter, tasks, decisions, memories]);
}

const FILTERS: { value: ActivityFilter; label: string }[] = [
  { value: "all", label: "All" },
  { value: "talk", label: "Talk" },
  { value: "work", label: "Workers" },
  { value: "changes", label: "Changes" },
  { value: "needs", label: "Needs you" },
];

/** What still waits on you in this project, pinned above the timeline. */
function Pinned({ pid }: { pid: string }) {
  const decisions = useStore((s) => s.decisions);
  const memories = useStore((s) => s.memoryProposals);
  const open = useMemo(() => [
    ...Object.values(decisions).filter((d) => d.project_id === pid && d.state === "open")
      .map((d) => ({ key: d.id, tag: d.number ? `D-${d.number}` : "Decision", text: d.question, to: href({ name: "decisions", project: pid, id: d.id }) })),
    ...Object.values(memories).filter((m) => m.project_id === pid && (m.state === "proposed" || m.state === "triage"))
      .map((m) => ({ key: m.id, tag: "Memory", text: m.text, to: href({ name: "memory", project: pid, id: m.id }) })),
  ], [decisions, memories, pid]);
  if (!open.length) return null;
  return (
    <section className="flex flex-col gap-1 rounded-m border border-violet/40 bg-violet/10 px-3 py-2" aria-label="Needs you" data-testid="activity-pinned">
      <span className="text-xs font-semibold text-violet">Needs you · {open.length}</span>
      {open.slice(0, 5).map((o) => (
        <a key={o.key} href={o.to} className="flex min-w-0 gap-2 text-s text-fg no-underline hover:text-link">
          <span className="flex-none font-mono text-[11px] text-faint">{o.tag}</span>
          <span className="truncate"><BeadText text={o.text} project={pid} /></span>
        </a>
      ))}
    </section>
  );
}

export function ActivityFeed({ project: pid }: { project: string }) {
  const [filter, setFilter] = useState<ActivityFilter>("all");
  const { entries, more, state, older } = useProjectActivity(pid);
  const { items, lanes } = useActivityItems(pid, entries, filter);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const before = more ? (
    <div className="flex justify-center pt-2">
      <Button disabled={loadingOlder} onClick={async () => { setLoadingOlder(true); try { await older(); } finally { setLoadingOlder(false); } }}>
        Show earlier
      </Button>
    </div>
  ) : null;
  const empty = state === "loading" ? "Loading…"
    : state === "unavailable" ? "This version of Quark has no activity timeline yet."
    : state === "error" ? "Couldn't read this project's activity."
    : filter === "needs" ? "Nothing waits on you here." : "Nothing happened yet.";
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2" data-testid="activity-feed">
      <Pinned pid={pid} />
      <SegmentedControl label="Show" value={filter} onChange={setFilter} segments={FILTERS} testid="activity-filter" />
      <ActivityLog items={items} lanes={lanes} before={before} empty={empty} className="flex-1 rounded-m border border-line bg-bg" label="Project activity" />
    </div>
  );
}
