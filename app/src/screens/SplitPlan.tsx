// The plan to split a project into teams where it lives (quark#614): who takes what, what is in the
// way, and what will wait across projects. Items can go to another team here; only this screen
// applies the plan. Then it shows the teams being set up, the result, and Undo.
import React, { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError, type Project } from "../api";
import type { ProjectSplit, SplitItem, SplitPreview, SplitReport, SplitSpec } from "../api/splits";
import { askToChange, PlanSplitButton, UndoSplitDialog } from "../components/ProjectSplit";
import { href } from "../nav";
import { at, dropTeam, itemsOf, listed, OFFICE, plural, reassign, renameTeam, splitRows, waits, type SplitRow } from "../splitPlan";
import { addProject, useStore } from "../store";
import { ago, errText } from "../util";
import { Banner, Button, ButtonLink, cx, Dialog, EmptyState, Field, Fit, Select, TextInput } from "../ui";

const POLL_MS = 3000;
const PAGE = 20;
const KIND = { issue: "Issue", memory: "Memory", artifact: "Library", decision: "Decision" } as const;

const panel = "min-w-0 rounded-m border border-line bg-surface-1";
const heading = "m-0 font-sans text-m font-semibold text-fg";

export function SplitPlan({ project: pid }: { project: string }) {
  const project = useStore((s) => s.projects[pid]);
  const [split, setSplit] = useState<ProjectSplit | null | undefined>(undefined);
  const [err, setErr] = useState<string | null>(null);
  // This window's apply, whose answer says why a team is not set up.
  const [applying, setApplying] = useState(false);
  const [report, setReport] = useState<SplitReport | null>(null);
  const [failed, setFailed] = useState<string | null>(null);

  // The coordinator and other windows change the plan too, and a split runs for minutes.
  useEffect(() => {
    let live = true;
    const load = () => api.projectSplit(pid)
      .then((s) => { if (live) { setErr(null); setSplit((was) => (JSON.stringify(was) === JSON.stringify(s) ? was : s)); } })
      .catch((e) => { if (live) setErr(errText(e)); });
    void load();
    const t = setInterval(load, POLL_MS);
    return () => { live = false; clearInterval(t); };
  }, [pid]);

  const apply = useCallback(async (revision: number) => {
    setApplying(true); setReport(null); setFailed(null);
    try {
      const r = await api.applySplit(pid, revision);
      setReport(r); setSplit(r.split);
      await Promise.all([pid, ...(r.split.teams ?? []).map((t) => t.project_id)].map((id) => api.project(id).then(addProject).catch(() => undefined)));
    } catch (e) {
      setFailed(errText(e));
      await api.projectSplit(pid).then(setSplit).catch(() => undefined);
    } finally { setApplying(false); }
  }, [pid]);

  if (!project) return <div className="empty">Waiting for the daemon…</div>;
  const body = () => {
    if (split === undefined) return err ? <Banner tone="danger" title="Quark could not read the split plan.">{err}</Banner> : <span className="text-dim">Reading the plan…</span>;
    if (split === null) {
      return (
        <EmptyState title="No plan to split this project" testid="no-split" action={<PlanSplitButton project={project} kind="primary" />}>
          The coordinator writes one for you to review. Nothing changes until you apply it.
        </EmptyState>
      );
    }
    if (split.state === "proposed" && !applying) return <Review project={project} split={split} failed={failed} onSplit={setSplit} onApply={apply} />;
    if (split.state === "applied") return <Applied project={project} split={split} onUndone={setSplit} />;
    return <Applying project={project} split={split} running={applying || !!split.running} report={report} failed={failed} onApply={apply} onUndone={setSplit} />;
  };
  return (
    <main className="min-h-0 flex-1 overflow-y-auto font-sans text-control text-fg" data-testid="split-plan">
      <div className="mx-auto flex max-w-[1180px] flex-col gap-4 px-6 pt-5 pb-16">
        <nav aria-label="Breadcrumb" className="text-dim">
          <a className="text-dim no-underline hover:text-fg" href={href({ name: "settings", project: pid, group: "lifecycle", setting: "split" })}>Settings</a> / Split into teams
        </nav>
        {body()}
      </div>
    </main>
  );
}

function repoLine(r: SplitRow): string {
  if (!r.target) return "Program office";
  const repos = r.target.repos;
  if (!repos) return "All of this project's repos";
  return repos.length ? `${repos.length === 1 ? "Repo" : "Repos"}: ${repos.join(", ")}` : "No repos";
}

function Review({ project, split: latest, failed, onSplit, onApply }: {
  project: Project; split: ProjectSplit; failed: string | null; onSplit: (s: ProjectSplit | null) => void; onApply: (revision: number) => Promise<void>;
}) {
  const pid = project.id;
  // The plan and what it does, together: the old pair stays up while a change is worked out.
  const [view, setView] = useState<{ split: ProjectSplit; preview: SplitPreview } | null>(null);
  const split = view?.split ?? latest, preview = view?.preview ?? null;
  const [unfit, setUnfit] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [discarding, setDiscarding] = useState(false);

  // An answer for a plan that has changed since is dropped: the newer plan has its own on the way.
  const current = useRef(latest);
  current.current = latest;
  const load = useCallback(async () => {
    try {
      const next = await api.splitPreview(pid);
      if (current.current !== latest) return;
      setView({ split: latest, preview: next }); setUnfit(null);
    } catch (e) {
      if (current.current !== latest) return;
      setView(null); setUnfit(errText(e));
    }
    setSaving(false);
  }, [pid, latest]);
  useEffect(() => { void load(); }, [load]);
  // Workers finish on their own while this waits for them.
  const blocks = (preview?.checks ?? []).filter((c) => c.level === "block");
  const blocked = blocks.length > 0;
  useEffect(() => {
    if (!blocked) return;
    const t = setInterval(() => void load(), 15000);
    return () => clearInterval(t);
  }, [blocked, load]);

  const teams = split.spec.targets.map((t) => t.name);
  const n = plural(teams.length, "team");

  const move = async (item: SplitItem, to: string) => {
    if (preview && at(item) !== to) await save(reassign(split.spec, preview, item, to));
  };
  const save = async (spec: SplitSpec) => {
    if (saving) return;
    setSaving(true); setErr(null);
    try { onSplit(await api.saveSplit(pid, spec, split.revision)); }
    catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        await api.projectSplit(pid).then(onSplit).catch(() => setSaving(false));
        setErr("The plan changed since you opened it, so make your change again if it still fits.");
      } else { setErr(errText(e)); setSaving(false); }
    }
  };
  const actions = (
    <>
      <Button disabled={saving} onClick={() => askToChange(pid)} data-testid="split-ask">Ask the coordinator to change it</Button>
      <Button kind="quiet" disabled={saving} onClick={() => setDiscarding(true)} data-testid="split-discard">Discard the plan</Button>
    </>
  );

  return (
    <>
      <header className="flex flex-wrap items-start justify-between gap-x-4 gap-y-1">
        <div className="flex min-w-0 flex-[1_1_520px] flex-col gap-1">
          <Fit as="h1" lines={2} className="m-0 font-sans text-[20px] font-semibold">Split {project.name} into {n}</Fit>
          <span className="text-dim">{project.name} stays as their program office and keeps what no team takes. Nothing changes until you split it, and you can undo it after.</span>
        </div>
        <span className="text-dim">Plan by {split.updated_by === "coordinator" ? "the coordinator" : split.updated_by}, changed {ago(split.updated_at)}</span>
      </header>
      {(err ?? failed) && <Banner tone="danger" title={err ? "Your change was not saved." : "The project was not split."} testid="split-error">{err ?? failed}</Banner>}
      {unfit && <Banner tone="danger" title="This plan no longer fits the project." testid="split-unfit">{unfit}. Ask the coordinator to change it.</Banner>}
      {!preview && !unfit && <span className="text-dim">Working out what goes where…</span>}
      {preview && <Plan project={project} split={split} preview={preview} saving={saving} onMove={move} onSpec={(spec) => void save(spec)} />}
      <div className="flex flex-wrap items-center gap-2 pt-1">
        <Button kind="primary" disabled={!preview || blocked || saving} onClick={() => void onApply(split.revision)} data-testid="split-apply">{`Split into ${n}`}</Button>
        {actions}
        <span className="text-dim" role="status">{saving ? "Saving…" : blocked ? `Waiting for the ${blocks.length === 1 ? "issue" : "issues"} above.` : ""}</span>
      </div>
      <Dialog open={discarding} onOpenChange={setDiscarding} title="Discard the split plan?" danger keep="Keep the plan" action="Discard the plan" testid="discard-split"
        onAction={async () => { await api.discardSplit(pid); onSplit(null); }}>
        {project.name} stays one project. You can ask the coordinator for a new plan at any time.
      </Dialog>
    </>
  );
}

function Plan({ project, split, preview, saving, onMove, onSpec }: {
  project: Project; split: ProjectSplit; preview: SplitPreview; saving: boolean; onMove: (i: SplitItem, to: string) => void; onSpec: (spec: SplitSpec) => void;
}) {
  const rows = splitRows(split.spec, preview, project.name);
  // By place in the plan: a renamed team gets another key.
  const [on, setOn] = useState(0);
  const pickedAt = Math.min(on, rows.length - 1);
  const picked = rows[pickedAt];
  const [asking, setAsking] = useState<"rename" | "drop" | null>(null);
  const [typed, setName] = useState("");
  const newName = typed.trim();
  const taken = rows.some((r, i) => i !== pickedAt && r.name.toLowerCase() === newName.toLowerCase());
  const [shown, setShown] = useState(PAGE);
  const items = itemsOf(preview.items, picked.key);
  const waiting = waits(preview);
  const name = (key: string) => rows.find((r) => r.key === key)?.name ?? project.name;
  const held = preview.items.filter((i) => i.in_work && at(i) !== OFFICE);
  const warnings = (preview.checks ?? []).filter((c) => c.level === "warn");
  const otherBlocks = (preview.checks ?? []).filter((c) => c.level === "block" && c.code !== "issue_in_work");

  const note = (i: SplitItem): string | null => {
    if (i.kind !== "issue") return null;
    if (i.in_work) return "A worker or an open pull request has it";
    const on = waiting.filter((w) => w.issue.id === i.id);
    if (on.length) return `Waits for ${listed(on.map((w) => `${w.on.id} (${name(w.to)})`))}`;
    const by = waiting.filter((w) => w.on.id === i.id).length;
    if (by) return `${plural(by, "issue")} elsewhere ${by === 1 ? "waits" : "wait"} for it`;
    return i.closed ? "Closed" : null;
  };

  return (
    <>
      {held.length > 0 && (
        <section role="status" className="flex flex-col gap-2 rounded-m border border-yellow/50 bg-yellow/10 px-4 py-3" data-testid="split-blocked">
          <b className="font-semibold text-yellow">{plural(held.length, "issue is", "issues are")} being worked on.</b>
          {held.map((i) => (
            <div key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <span className="flex min-w-0 flex-[1_1_420px] flex-col">
                <Fit lines={2}>{i.id} “{i.title}”</Fit>
                <span className="text-dim">Has a worker or an open pull request. Wait for it to land, or keep the issue here.</span>
              </span>
              <Button disabled={saving} onClick={() => onMove(i, OFFICE)} data-testid="keep-issue">{`Keep it in ${project.name}`}</Button>
              {i.task_id && <ButtonLink kind="quiet" href={href({ name: "task", id: i.task_id })}>Open the worker</ButtonLink>}
            </div>
          ))}
        </section>
      )}
      {otherBlocks.map((c) => <Banner key={c.message} tone="danger" title="In the way.">{c.message}</Banner>)}
      <div className="flex flex-wrap items-start gap-4">
        <section className={cx(panel, "flex-[1_1_420px] overflow-hidden")} aria-label="Teams">
          <div className="grid grid-cols-[minmax(0,1fr)_58px_72px_58px] gap-2 border-b border-line px-4 py-2.5 text-dim" aria-hidden="true">
            <span>Goes to</span><span className="text-right">Issues</span><span className="text-right">Memories</span><span className="text-right">Library</span>
          </div>
          {rows.map((r, n) => (
            <button key={r.key} type="button" aria-pressed={r.key === picked.key} onClick={() => { setOn(n); setShown(PAGE); }} data-testid="split-team"
              aria-label={`${r.name}: ${plural(r.counts.issues, "issue")}, ${plural(r.counts.memories, "memory", "memories")}, ${plural(r.counts.artifacts, "library file")}`}
              className={cx("grid w-full cursor-pointer grid-cols-[minmax(0,1fr)_58px_72px_58px] gap-2 border-0 border-b border-solid border-line px-4 py-3 text-left font-sans text-control text-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent",
                r.key === picked.key ? "bg-selection" : "bg-transparent hover:bg-selection-subtle")}>
              <span className="flex min-w-0 flex-col gap-0.5"><Fit as="strong" className="font-semibold">{r.name}</Fit><Fit className="text-dim">{repoLine(r)}</Fit></span>
              <span className="text-right tabular-nums">{r.counts.issues}</span>
              <span className="text-right tabular-nums">{r.counts.memories}</span>
              <span className="text-right tabular-nums">{r.counts.artifacts}</span>
            </button>
          ))}
          <div className="px-4 py-2.5 text-dim">Closed issues move too, so each team keeps its history. Decisions stay with {project.name}.</div>
        </section>
        <section className={cx(panel, "flex-[1.3_1_480px]")} aria-label={picked.name} data-testid="split-items">
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3">
            <span className="flex min-w-0 flex-[1_1_200px] flex-col gap-0.5"><Fit as="h2" className={heading}>{picked.name}</Fit><Fit className="text-dim">{repoLine(picked)}</Fit></span>
            {picked.target && (
              <span className="flex gap-1">
                <Button kind="quiet" disabled={saving} onClick={() => { setName(picked.name); setAsking("rename"); }} data-testid="rename-team">Rename</Button>
                <Button kind="quiet" disabled={saving || rows.length < 3} onClick={() => setAsking("drop")} data-testid="drop-team"
                  title={rows.length < 3 ? "It is the only team. Discard the plan instead." : undefined}>Drop this team</Button>
              </span>
            )}
          </div>
          <Fit as="div" lines={3} className="mx-4 my-3 text-dim">
            {picked.target ? (picked.target.goal ? `Goal: ${picked.target.goal}` : `Same goal as ${project.name}.`) : "Keeps the plan, all decisions and the memories every team reads."}
          </Fit>
          {items.length === 0 && <div className="px-4 py-3 text-dim">Nothing goes here.</div>}
          {items.slice(0, shown).map((i) => {
            const why = note(i);
            return (
              <div key={`${i.kind}:${i.id}`} className="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-line px-4 py-2" data-testid="split-item">
                <span className="w-[58px] text-dim">{KIND[i.kind]}</span>
                <span className="flex min-w-0 flex-[1_1_200px] flex-col">
                  <Fit lines={2}>{i.kind === "issue" ? `${i.id} ${i.title}` : i.title || i.id}</Fit>
                  {why && <Fit lines={2} className="text-dim">{why}</Fit>}
                </span>
                <Select value={at(i)} disabled={saving} onValueChange={(to) => onMove(i, to)} aria-label={`Where ${i.kind === "issue" ? i.id : i.title || i.id} goes`} className="w-44">
                  {rows.map((r) => <option key={r.key} value={r.key}>{r.key === OFFICE ? `${r.name} keeps it` : r.name}</option>)}
                </Select>
              </div>
            );
          })}
          {items.length > shown && (
            <div className="px-2 py-1.5"><Button kind="quiet" onClick={() => setShown(shown + 100)} data-testid="split-more">{`Show ${Math.min(100, items.length - shown)} more${items.length - shown > 100 ? ` of ${items.length - shown}` : ""}`}</Button></div>
          )}
        </section>
      </div>
      <Dialog open={asking === "rename"} onOpenChange={() => setAsking(null)} title={`Rename ${picked.name}`} form keep="Cancel" action="Rename" testid="rename-team-dialog"
        canAct={newName !== "" && newName !== picked.name && !taken} onAction={() => onSpec(renameTeam(split.spec, pickedAt, newName))}>
        <Field label="Team name" error={taken ? "Another project in this plan has that name." : undefined}>
          <TextInput value={typed} onChange={(e) => setName(e.target.value)} />
        </Field>
      </Dialog>
      <Dialog open={asking === "drop"} onOpenChange={() => setAsking(null)} title={`Drop ${picked.name} from the plan?`} keep="Keep the team" action="Drop the team" testid="drop-team-dialog"
        onAction={() => onSpec(dropTeam(split.spec, pickedAt))}>
        What it was to take stays in {project.name}: {plural(picked.counts.issues, "issue")}, {plural(picked.counts.memories, "memory", "memories")} and {plural(picked.counts.artifacts, "library file")}. You can still give them to another team.
      </Dialog>
      {waiting.length > 0 && (
        <section className={cx(panel, "flex flex-col gap-1.5 px-4 py-3")} data-testid="split-waits">
          <h2 className={heading}>{waiting.length === 1 ? "1 issue will wait on another project's" : `${waiting.length} issues will wait on another project's`}</h2>
          {waiting.map((w) => (
            <Fit as="div" lines={2} key={`${w.issue.id}>${w.on.id}`}>
              <b className="font-semibold">{w.issue.id}</b> {w.issue.title} <span className="text-dim">({name(w.from)}) waits for</span> <b className="font-semibold">{w.on.id}</b> {w.on.title} <span className="text-dim">({name(w.to)})</span>
            </Fit>
          ))}
        </section>
      )}
      {warnings.length > 0 && (
        <section className={cx(panel, "px-4 py-3 wrap-anywhere")} data-testid="split-setup">
          <b className="font-semibold">Set up after the split:</b> <span className="text-dim">{warnings.map((c) => c.message).join(". ")}.</span>
        </section>
      )}
    </>
  );
}

function Applying({ project, split, running, report, failed, onApply, onUndone }: {
  project: Project; split: ProjectSplit; running: boolean; report: SplitReport | null; failed: string | null; onApply: (revision: number) => Promise<void>; onUndone: (s: ProjectSplit) => void;
}) {
  const teams = split.teams ?? [];
  const known = useStore((s) => s.projects);
  const [undoing, setUndoing] = useState(false);
  // Teams appear as they are made, and each one's status tells how far it is.
  const ids = useRef<string[]>([]);
  ids.current = teams.map((t) => t.project_id);
  useEffect(() => {
    const load = () => ids.current.forEach((id) => { api.project(id).then(addProject).catch(() => undefined); });
    load();
    const t = setInterval(load, POLL_MS);
    return () => clearInterval(t);
  }, [teams.length]);

  const row = (name: string, i: number) => {
    const p = teams[i] && known[teams[i].project_id];
    const why = running ? null : report?.import.targets.find((t) => t.name === name && t.outcome !== "imported")?.detail;
    const [text, tone] = !p ? ["Next", "text-dim"]
      : p.status === "failed" ? [p.status_detail ?? "Setting it up failed", "text-danger-fg"]
      : p.status === "ready" ? ["Set up", "text-green"]
      : [p.status_detail || "Getting its repos", "text-blue"];
    return (
      <li key={name} className="flex flex-wrap justify-between gap-x-4">
        <Fit className="flex-[1_1_200px]">{name}</Fit><span className={cx("min-w-0 wrap-anywhere", tone)}>{why ?? text}</span>
      </li>
    );
  };
  return (
    <section className={cx(panel, "flex flex-col gap-2 px-4 py-3")} data-testid="split-progress" aria-live="polite">
      <h1 className={cx(heading, "wrap-anywhere")}>{running ? `Splitting ${project.name}…` : `The split of ${project.name} stopped part way`}</h1>
      <ul className="m-0 flex list-none flex-col gap-1.5 p-0">{split.spec.targets.map((t, i) => row(t.name, i))}</ul>
      <span className="text-dim">{project.name} keeps everything until {split.spec.targets.length === 1 ? "the team is" : "all the teams are"} ready. If one fails, finish later or undo.</span>
      {failed && <Banner tone="danger" title="The split did not finish.">{failed}</Banner>}
      {!running && (
        <div className="flex flex-wrap items-center gap-2">
          <Button kind="primary" data-testid="split-finish" onClick={() => void onApply(split.revision)}>Finish the split</Button>
          <Button kind="quiet" onClick={() => setUndoing(true)} data-testid="split-undo">Undo the split…</Button>
        </div>
      )}
      <UndoSplitDialog project={project} split={split} open={undoing} onOpenChange={setUndoing} onUndone={onUndone} />
    </section>
  );
}

function Applied({ project, split, onUndone }: { project: Project; split: ProjectSplit; onUndone: (s: ProjectSplit) => void }) {
  const teams = split.teams ?? [];
  const [undoing, setUndoing] = useState(false);
  return (
    <section className={cx(panel, "flex flex-col gap-2 px-4 py-3")} data-testid="split-applied">
      <h1 className={cx(heading, "wrap-anywhere")}>{project.name} is now the program office of {plural(teams.length, "team")}</h1>
      <span className="text-dim">Issues that went are closed here as “Moved to {teams[0]?.name ?? "the team"}”, so links to them still work. Add secrets and a cloud account to the teams that need them.</span>
      <div className="flex flex-wrap items-center gap-2 pt-1">
        {teams.map((t) => <ButtonLink key={t.project_id} href={href({ name: "project", id: t.project_id })}>{`Open ${t.name}`}</ButtonLink>)}
        <Button kind="quiet" onClick={() => setUndoing(true)} data-testid="split-undo">Undo the split…</Button>
      </div>
      <UndoSplitDialog project={project} split={split} open={undoing} onOpenChange={setUndoing} onUndone={onUndone} />
    </section>
  );
}
