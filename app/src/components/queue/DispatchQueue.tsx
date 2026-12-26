// The dispatch queue, live: tasks waiting for a worker and why, who is running on which account, how
// many waited over the last hours, and the two holds a person has: pausing, and how many workers a
// project runs at once. With a project it shows only that one (its Dispatch settings); without, all.
import { useEffect, useMemo, useState } from "react";
import { api, DispatchQueue as Queue, NotAvailable, QueueControls } from "../../api";
import { href } from "../../nav";
import { backlogBars, controlsOf, globalPauseControls, queueView } from "../../queue";
import { unlistedIds } from "../../shell/groups";
import { useShowHidden } from "../../shell/reveal";
import { loadAccounts, useStore } from "../../store";
import { Banner, Button, ButtonLink, EventSpark, FormError, Lane, LaneCard, ProjectLabel, SectionLabel, Select, SlotTrack, StatTile } from "../../ui";
import { BeadMarkdown, BeadText } from "../../ui/BeadText";
import { ago, errText } from "../../util";
import { HarnessLogo } from "../WorkerCard/HarnessLogo";

const EVERY_MS = 15_000;
const SHOWN = 8;
const LIMITS = [1, 2, 3, 4, 5, 6, 8, 10, 12, 16];

export function DispatchQueue({ project }: { project?: string }) {
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const accounts = useStore((s) => s.accounts);
  const showHidden = useShowHidden();
  const [queue, setQueue] = useState<Queue | null>(null);
  const [old, setOld] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [all, setAll] = useState(false);
  const [now, setNow] = useState(() => new Date());

  useEffect(() => {
    let live = true;
    const load = () => {
      if (document.hidden) return;
      setNow(new Date());
      api.dispatchQueue(project).then((q) => { if (live) { setQueue(q); setError(null); } })
        .catch((e) => { if (live) { if (e instanceof NotAvailable) setOld(true); else setError(errText(e)); } });
    };
    load();
    void loadAccounts().catch(() => undefined);
    const t = setInterval(load, EVERY_MS);
    return () => { live = false; clearInterval(t); };
  }, [project]);

  const listed = useMemo(() => {
    const hidden = unlistedIds(projects, showHidden);
    return Object.values(projects).filter((p) => (project ? p.id === project : !hidden.has(p.id))).sort((a, b) => a.name.localeCompare(b.name));
  }, [projects, showHidden, project]);
  const view = useMemo(() => {
    const ids = new Set(listed.map((p) => p.id));
    return queueView(Object.values(tasks).filter((t) => ids.has(t.project_id)), Object.values(accounts), now);
  }, [tasks, accounts, listed, now]);

  const set = async (controls: QueueControls, pid?: string) => {
    if (busy) return;
    setBusy(true); setError(null);
    try {
      const answer = await api.setDispatchQueue(controls, pid);
      // The answer to a project's change holds that project alone.
      setQueue(pid && !project ? await api.dispatchQueue() : answer);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  const mine = project ? controlsOf(queue, project) : null;
  const paused = !!queue && (queue.paused || !!mine?.paused);
  const pauseMine = () => (mine ? set({ paused: !mine.paused, max_workers: mine.max_workers }, project) : queue && set(globalPauseControls(queue)));
  const pause = queue && !(project && queue.paused) && (
    <Button disabled={busy} onClick={() => void pauseMine()} data-testid="queue-pause">
      {paused ? "Resume dispatch" : project ? "Pause this project" : "Pause all dispatch"}
    </Button>
  );
  const startAnyway = async () => {
    if (busy) return;
    setBusy(true); setError(null);
    try {
      setQueue(await api.startAnyway());
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  const backlog = queue && backlogBars(queue.backlog);
  const waiting = all ? view.waiting : view.waiting.slice(0, SHOWN);
  return (
    <div className="flex min-w-0 flex-col gap-5 font-sans text-control" data-testid="dispatch-queue">
      {queue?.pressure_hold && (
        <Banner tone="warn" testid="queue-overloaded" title="New workers wait: this machine is overloaded."
          action={<Button disabled={busy} onClick={() => void startAnyway()} data-testid="queue-start-anyway">Start anyway</Button>}>
          {queue.pressure_hold} Running workers carry on, and new workers start by themselves when the pressure eases.
        </Banner>
      )}
      {paused ? (
        <Banner tone="warn" testid="queue-paused" title={queue.paused ? "Dispatch is paused for every project." : "Dispatch is paused for this project."}
          action={project && queue.paused ? <ButtonLink href={href({ name: "defaults" })}>Open Dispatch</ButtonLink> : pause}>
          No new worker starts. Running workers carry on, and waiting tasks keep their place.
        </Banner>
      ) : pause && <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="m-0 text-s text-dim">Tasks start in this order as soon as a worker has room.</p>{pause}
      </div>}
      {error && <FormError testid="queue-error">{error}</FormError>}
      {old && <p className="m-0 text-s text-dim" data-testid="queue-old">Pausing, worker limits and the backlog need a newer Quark.</p>}

      <div className="grid grid-cols-[repeat(auto-fit,minmax(150px,1fr))] gap-3">
        <StatTile label="Waiting" value={view.waiting.length} context={view.waiting[0] ? `the first since ${ago(view.waiting[0].task.created_at)}` : "nothing waits"} testid="queue-stat-waiting" />
        <StatTile label="Running" value={view.running} context={view.running === 1 ? "worker" : "workers"} testid="queue-stat-running" />
        <StatTile label="Finished today" value={view.finished.length} context={view.finished[0] ? `the last ${ago(view.finished[0].updated_at)}` : "none yet"} testid="queue-stat-finished" />
        <StatTile label="Out of quota" value={view.spent} context={view.spent === 1 ? "account" : "accounts"} level={view.spent ? "warn" : undefined} testid="queue-stat-spent" />
      </div>

      {backlog && backlog.most > 0 && (
        <section className="flex min-w-0 flex-col gap-2" aria-label="Backlog" data-testid="queue-backlog">
          <SectionLabel>Waiting, last 6 hours</SectionLabel>
          <EventSpark bars={backlog.bars} label={`At most ${backlog.most} waited at once in the last 6 hours`} from={backlog.from} to="now" />
        </section>
      )}

      <div className="grid grid-cols-[repeat(auto-fit,minmax(300px,1fr))] items-start gap-4">
        <Lane state="queued" title="Waiting" count={view.waiting.length} empty="Nothing waits for a worker." testid="queue-waiting">
          {waiting.map((w) => (
            <LaneCard key={w.task.id} testid="queue-card" state={w.needsAgent ? "warn" : "queued"} kind={w.needsAgent ? "Needs an agent" : "Waiting"}
              project={!project && <ProjectLabel project={w.task.project_id} size="sm" />} when={ago(w.task.created_at)} href={href({ name: "task", id: w.task.id })}
              title={<BeadMarkdown inline link={false} text={w.task.title} project={w.task.project_id} />} detail={<BeadText text={w.why} project={w.task.project_id} />} />
          ))}
          {view.waiting.length > SHOWN && <Button kind="quiet" onClick={() => setAll(!all)}>{all ? "Show fewer" : `Show ${view.waiting.length - SHOWN} more`}</Button>}
        </Lane>
        <Lane state="busy" title="Running" count={view.running} empty="No worker is running." testid="queue-running">
          {view.tracks.map((t) => (
            <SlotTrack key={t.key} testid="queue-track" label={t.label} mark={<HarnessLogo harness={t.harness} size={16} />} slots={t.slots} held={t.held} note={t.note} />
          ))}
        </Lane>
      </div>

      {queue && !project && (
        <section className="flex min-w-0 flex-col gap-2" aria-label="Workers at once on this machine" data-testid="queue-machine-limit">
          <SectionLabel>Workers at once on this machine</SectionLabel>
          <p className="m-0 text-s text-dim">Across every project. A lower limit stops nobody: new workers wait until the machine is under it.</p>
          <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2 rounded-l border border-line bg-surface-1 px-3 py-2">
            <span className="flex min-w-0 flex-1 basis-[160px]">This machine</span>
            <Select className="w-36" value={String(queue.machine_max_workers ?? 0)} disabled={busy} aria-label="Workers at once on this machine" testid="queue-machine-limit-select"
              onValueChange={(v) => void set({ paused: queue.paused, machine_max_workers: Number(v) || null })}>
              <option value="0">No limit</option>
              {(LIMITS.includes(queue.machine_max_workers ?? 0) || !queue.machine_max_workers ? LIMITS : [...LIMITS, queue.machine_max_workers!].sort((a, b) => a - b)).map((n) => <option key={n} value={String(n)}>{n}</option>)}
            </Select>
          </div>
        </section>
      )}
      {queue && (
        <section className="flex min-w-0 flex-col gap-2" aria-label="Workers at once" data-testid="queue-limits">
          <SectionLabel>Workers at once</SectionLabel>
          <p className="m-0 text-s text-dim">A lower limit stops nobody: new workers wait until the project is under it.</p>
          <div className="flex min-w-0 flex-col rounded-l border border-line bg-surface-1">
            {listed.filter((p) => !p.archived_at).map((p) => {
              const c = controlsOf(queue, p.id);
              const now = c.max_workers ?? 0;
              return (
                <div key={p.id} data-testid="queue-limit" data-project={p.id} className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2 border-0 border-b border-solid border-line px-3 py-2 last:border-b-0">
                  <span className="flex min-w-0 flex-1 basis-[160px]"><ProjectLabel project={p.id} size="sm" /></span>
                  {!project && c.paused && <span className="text-s text-yellow">Paused</span>}
                  <Select className="w-36" value={String(now)} disabled={busy} aria-label={`Workers at once, ${p.name}`} testid="queue-limit-select"
                    onValueChange={(v) => void set({ paused: c.paused, max_workers: Number(v) || null }, p.id)}>
                    <option value="0">No limit</option>
                    {(LIMITS.includes(now) || !now ? LIMITS : [...LIMITS, now].sort((a, b) => a - b)).map((n) => <option key={n} value={String(n)}>{n}</option>)}
                  </Select>
                  {!project && (
                    <Button kind="quiet" disabled={busy} onClick={() => void set({ paused: !c.paused, max_workers: c.max_workers }, p.id)} aria-label={`${c.paused ? "Resume" : "Pause"} ${p.name}`}>
                      {c.paused ? "Resume" : "Pause"}
                    </Button>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      )}
    </div>
  );
}
