// The plan to hand work to another project, or to merge this one into it (quark#614): what goes,
// what is in the way and what changes for it. Only this screen applies the plan. Then it shows how
// it went, and Undo.
import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, ApiError, type Project } from "../api";
import type { SplitItem } from "../api/splits";
import type { ProjectTransfer, TransferPreview, TransferSpec } from "../api/transfers";
import { askToChangeTransfer, PlanTransferButton, UndoTransferDialog } from "../components/ProjectTransfer";
import { href } from "../nav";
import { itemsOf, keepHere, plural, waits } from "../splitPlan";
import { addProject, useStore } from "../store";
import { ago, errText } from "../util";
import { Banner, Button, ButtonLink, cx, Dialog, EmptyState, Fit } from "../ui";

const POLL_MS = 3000;
const PAGE = 20;
const KIND = { issue: "Issue", memory: "Memory", artifact: "Library", decision: "Decision" } as const;
/** Checks this screen says in its own place. */
const SAID = new Set(["issue_in_work", "memory_renamed", "file_renamed", "repos_added"]);

const panel = "min-w-0 rounded-m border border-line bg-surface-1";
const heading = "m-0 font-sans text-m font-semibold text-fg";

export function TransferPlan({ project: pid }: { project: string }) {
  const project = useStore((s) => s.projects[pid]);
  const [plan, setPlan] = useState<ProjectTransfer | null | undefined>(undefined);
  const [err, setErr] = useState<string | null>(null);
  const [applying, setApplying] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);

  // The coordinator and other windows change the plan too.
  useEffect(() => {
    let live = true;
    const load = () => api.projectTransfer(pid)
      .then((t) => { if (live) { setErr(null); setPlan((was) => (JSON.stringify(was) === JSON.stringify(t) ? was : t)); } })
      .catch((e) => { if (live) setErr(errText(e)); });
    void load();
    const t = setInterval(load, POLL_MS);
    return () => { live = false; clearInterval(t); };
  }, [pid]);

  const apply = useCallback(async (t: ProjectTransfer) => {
    setApplying(true); setFailed(null);
    try {
      setPlan(await api.applyTransfer(pid, t.revision));
      await Promise.all([pid, t.spec.to].map((id) => api.project(id).then(addProject).catch(() => undefined)));
    } catch (e) {
      setFailed(errText(e));
      await api.projectTransfer(pid).then(setPlan).catch(() => undefined);
    } finally { setApplying(false); }
  }, [pid]);

  const to = useStore((s) => (plan ? s.projects[plan.spec.to]?.name : undefined)) ?? "the other project";
  if (!project) return <div className="empty">Waiting for the daemon…</div>;
  const merge = !!plan?.spec.merge;
  const body = () => {
    if (plan === undefined) return err ? <Banner tone="danger" title="Quark could not read the plan.">{err}</Banner> : <span className="text-dim">Reading the plan…</span>;
    if (plan === null) {
      return (
        <EmptyState title="No plan to hand work over" testid="no-transfer" action={<PlanTransferButton project={project} />}>
          The coordinator writes one for you to review. Nothing changes until you apply it.
        </EmptyState>
      );
    }
    if (plan.state === "proposed" && !applying) return <Review project={project} plan={plan} to={to} failed={failed} onPlan={setPlan} onApply={apply} />;
    return <Result project={project} plan={plan} to={to} running={applying || !!plan.running} failed={failed} onApply={apply} onUndone={setPlan} />;
  };
  return (
    <main className="min-h-0 flex-1 overflow-y-auto font-sans text-control text-fg" data-testid="transfer-plan">
      <div className="mx-auto flex max-w-[1180px] flex-col gap-4 px-6 pt-5 pb-16">
        <nav aria-label="Breadcrumb" className="text-dim">
          <a className="text-dim no-underline hover:text-fg" href={href({ name: "settings", project: pid, group: "lifecycle", setting: merge ? "merge" : "transfer" })}>Settings</a> / {merge ? "Merge into another project" : "Hand work over"}
        </nav>
        {body()}
      </div>
    </main>
  );
}

function Review({ project, plan: latest, to, failed, onPlan, onApply }: {
  project: Project; plan: ProjectTransfer; to: string; failed: string | null; onPlan: (t: ProjectTransfer | null) => void; onApply: (t: ProjectTransfer) => Promise<void>;
}) {
  const pid = project.id;
  // The plan and what it does, together: the old pair stays up while a change is worked out.
  const [view, setView] = useState<{ plan: ProjectTransfer; preview: TransferPreview } | null>(null);
  const plan = view?.plan ?? latest, preview = view?.preview ?? null;
  const merge = !!plan.spec.merge;
  const [unfit, setUnfit] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [discarding, setDiscarding] = useState(false);

  // An answer for a plan that has changed since is dropped: the newer plan has its own on the way.
  const current = useRef(latest);
  current.current = latest;
  const load = useCallback(async () => {
    try {
      const next = await api.transferPreview(pid);
      if (current.current !== latest) return;
      setView({ plan: latest, preview: next }); setUnfit(null);
    } catch (e) {
      if (current.current !== latest) return;
      setView(null); setUnfit(errText(e));
    }
    setSaving(false);
  }, [pid, latest]);
  useEffect(() => { void load(); }, [load]);
  const blocks = (preview?.checks ?? []).filter((c) => c.level === "block").length;
  // Workers finish on their own while this waits for them.
  useEffect(() => {
    if (!blocks) return;
    const t = setInterval(() => void load(), 15000);
    return () => clearInterval(t);
  }, [blocks, load]);

  const save = async (spec: TransferSpec) => {
    if (saving) return;
    setSaving(true); setErr(null);
    try { onPlan(await api.saveTransfer(pid, spec, plan.revision)); }
    catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        await api.projectTransfer(pid).then(onPlan).catch(() => setSaving(false));
        setErr("The plan changed since you opened it, so make your change again if it still fits.");
      } else { setErr(errText(e)); setSaving(false); }
    }
  };
  const going = preview?.items.filter((i) => i.target != null) ?? [];
  const go = merge ? `Merge into ${to}` : `Hand over ${plural(going.length, "thing")}`;

  return (
    <>
      <header className="flex flex-wrap items-start justify-between gap-x-4 gap-y-1">
        <div className="flex min-w-0 flex-[1_1_520px] flex-col gap-1">
          <Fit as="h1" lines={2} className="m-0 font-sans text-[20px] font-semibold">{merge ? `Merge ${project.name} into ${to}` : `Hand work from ${project.name} to ${to}`}</Fit>
          <span className="text-dim wrap-anywhere">
            {merge ? `${to} takes everything below, then ${project.name} is archived. Nothing changes until you merge, and you can undo it after.`
              : "Issues keep their ids, history and comments. Nothing changes until you hand them over, and you can undo it after."}
          </span>
        </div>
        <span className="text-dim">Plan by {plan.updated_by === "coordinator" ? "the coordinator" : plan.updated_by}, changed {ago(plan.updated_at)}</span>
      </header>
      {(err ?? failed) && <Banner tone="danger" title={err ? "Your change was not saved." : merge ? "The project was not merged." : "Nothing was handed over."} testid="transfer-error">{err ?? failed}</Banner>}
      {unfit && <Banner tone="danger" title="This plan does not fit the projects now." testid="transfer-unfit">{unfit}.</Banner>}
      {!preview && !unfit && <span className="text-dim">Working out what goes…</span>}
      {preview && <Plan project={project} plan={plan} preview={preview} to={to} saving={saving} onSave={save} />}
      <div className="flex flex-wrap items-center gap-2 pt-1">
        <Button kind="primary" className="max-w-full" disabled={!preview || blocks > 0 || saving} onClick={() => void onApply(plan)} data-testid="transfer-apply"><Fit>{go}</Fit></Button>
        <Button disabled={saving} onClick={() => askToChangeTransfer(pid, merge)} data-testid="transfer-ask">Ask the coordinator to change it</Button>
        <Button kind="quiet" disabled={saving} onClick={() => setDiscarding(true)} data-testid="transfer-discard">Discard the plan</Button>
        <span className="text-dim" role="status">{saving ? "Saving…" : blocks ? "Waiting for what is above." : ""}</span>
      </div>
      <Dialog open={discarding} onOpenChange={setDiscarding} title={merge ? "Discard the plan to merge?" : "Discard the plan to hand work over?"} danger keep="Keep the plan" action="Discard the plan" testid="discard-transfer"
        onAction={async () => { await api.discardTransfer(pid); onPlan(null); }}>
        Everything stays in {project.name}. You can plan it again at any time.
      </Dialog>
    </>
  );
}

function Plan({ project, plan, preview, to, saving, onSave }: {
  project: Project; plan: ProjectTransfer; preview: TransferPreview; to: string; saving: boolean; onSave: (spec: TransferSpec) => void;
}) {
  const merge = !!plan.spec.merge;
  const [shown, setShown] = useState(PAGE);
  const items = useMemo(() => itemsOf(preview.items.filter((i) => i.target != null), preview.targets[0]?.dir ?? ""), [preview]);
  const checks = preview.checks ?? [];
  const held = items.filter((i) => i.in_work);
  const blocks = checks.filter((c) => c.level === "block" && !SAID.has(c.code));
  const renamed = checks.filter((c) => c.code === "memory_renamed" || c.code === "file_renamed");
  const warnings = checks.filter((c) => c.level === "warn" && !SAID.has(c.code));
  const waiting = waits(preview);
  const joined = preview.joined ?? [];
  const title = (id: string) => preview.items.find((i) => i.kind === "issue" && i.id === id)?.title;
  const keep = (i: SplitItem) => onSave(keepHere(plan.spec, preview, i));

  const note = (i: SplitItem): string | null => {
    if (i.in_work) return "A worker or an open pull request has it";
    if (i.known_there) return `${to} has the same one`;
    if (i.arrives_as) return `Arrives as ${i.arrives_as}`;
    if (i.kind === "decision") return `A copy goes; ${project.name} keeps its own`;
    if (i.kind !== "issue") return null;
    if (waiting.some((w) => w.issue.id === i.id)) return `Waits for an issue in ${project.name}`;
    const by = waiting.filter((w) => w.on.id === i.id).length;
    if (by) return `${plural(by, "issue")} in ${project.name} ${by === 1 ? "waits" : "wait"} for it`;
    return i.closed ? "Closed" : null;
  };

  return (
    <>
      {held.length > 0 && (
        <section role="status" className="flex flex-col gap-2 rounded-m border border-yellow/50 bg-yellow/10 px-4 py-3" data-testid="transfer-blocked">
          <b className="font-semibold text-yellow">{plural(held.length, "issue is", "issues are")} being worked on.</b>
          {held.map((i) => (
            <div key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <span className="flex min-w-0 flex-[1_1_420px] flex-col">
                <Fit lines={2}>{i.id} “{i.title}”</Fit>
                <span className="text-dim">Has a worker or an open pull request. {merge ? "The merge can start when it lands." : "Wait for it to land, or keep the issue here."}</span>
              </span>
              {!merge && items.length > 1 && <Button disabled={saving} onClick={() => keep(i)} data-testid="transfer-keep-held">Keep it here</Button>}
              {i.task_id && <ButtonLink kind={merge ? undefined : "quiet"} href={href({ name: "task", id: i.task_id })}>Open the worker</ButtonLink>}
            </div>
          ))}
        </section>
      )}
      {blocks.map((c) => <Banner key={c.message} tone="danger" title="In the way." testid="transfer-block">{c.message}.</Banner>)}
      {merge ? <Totals project={project} plan={plan} items={items} to={to} /> : (
        <section className={panel} aria-label={`Goes to ${to}`} data-testid="transfer-items">
          <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-3">
            <Fit as="h2" className={heading}>Goes to {to}</Fit><span className="text-dim">{plural(items.length, "thing")}</span>
          </div>
          {items.slice(0, shown).map((i) => {
            const why = note(i);
            return (
              <div key={`${i.kind}:${i.id}`} className="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-line px-4 py-2" data-testid="transfer-item">
                <span className="w-[58px] text-dim">{KIND[i.kind]}</span>
                <span className="flex min-w-0 flex-[1_1_260px] flex-col">
                  <Fit lines={2}>{i.kind === "issue" ? `${i.id} ${i.title}` : i.title || i.id}</Fit>
                  {why && <Fit lines={2} className="text-dim">{why}</Fit>}
                </span>
                {items.length > 1 && <Button kind="quiet" disabled={saving} onClick={() => keep(i)} aria-label={`Keep ${i.kind === "issue" ? i.id : i.title || i.id} here`} data-testid="transfer-keep">Keep it here</Button>}
              </div>
            );
          })}
          {items.length > shown && (
            <div className="border-t border-line px-2 py-1.5"><Button kind="quiet" onClick={() => setShown(shown + 100)} data-testid="transfer-more">{`Show ${Math.min(100, items.length - shown)} more`}</Button></div>
          )}
          <div className="border-t border-line px-4 py-2.5 text-dim wrap-anywhere">Everything else stays in {project.name}.</div>
        </section>
      )}
      {joined.length > 0 && (
        <section className={cx(panel, "flex flex-col gap-1.5 px-4 py-3")} data-testid="transfer-joined">
          <h2 className={heading}>{joined.length === 1 ? "1 link between them becomes an ordinary dependency" : `${joined.length} links between them become ordinary dependencies`}</h2>
          {joined.map((l) => {
            const mine = l.project_id === project.id;
            return (
              <Fit as="div" lines={2} key={`${l.issue_id}>${l.depends_on_issue}`}>
                <b className="font-semibold">{l.issue_id}</b> {mine && title(l.issue_id)} <span className="text-dim">({mine ? project.name : to}) waits for</span> <b className="font-semibold">{l.depends_on_issue}</b> {!mine && title(l.depends_on_issue)} <span className="text-dim">({mine ? to : project.name})</span>
              </Fit>
            );
          })}
        </section>
      )}
      {waiting.length > 0 && (
        <section className={cx(panel, "flex flex-col gap-1.5 px-4 py-3")} data-testid="transfer-waits">
          <h2 className={heading}>{waiting.length === 1 ? "1 issue will wait on another project's" : `${waiting.length} issues will wait on another project's`}</h2>
          {waiting.map((w) => (
            <Fit as="div" lines={2} key={`${w.issue.id}>${w.on.id}`}>
              <b className="font-semibold">{w.issue.id}</b> {w.issue.title} <span className="text-dim">({w.from ? to : project.name}) waits for</span> <b className="font-semibold">{w.on.id}</b> {w.on.title} <span className="text-dim">({w.to ? to : project.name})</span>
            </Fit>
          ))}
        </section>
      )}
      {renamed.length > 0 && (
        <section className={cx(panel, "flex flex-col gap-1.5 px-4 py-3 wrap-anywhere")} data-testid="transfer-renamed">
          <h2 className={heading}>Renamed on the way</h2>
          {renamed.map((c) => <div key={c.message}>{c.message}.</div>)}
        </section>
      )}
      {warnings.length > 0 && (
        <section className={cx(panel, "px-4 py-3 wrap-anywhere")} data-testid="transfer-stays">
          <b className="font-semibold">{merge ? "After the merge:" : "Worth knowing:"}</b> <span className="text-dim">{warnings.map((c) => c.message).join(". ")}.</span>
        </section>
      )}
    </>
  );
}

/** What a merge hands over, in numbers. */
function Totals({ project, plan, items, to }: { project: Project; plan: ProjectTransfer; items: SplitItem[]; to: string }) {
  const theirs = useStore((s) => s.projects[plan.spec.to]?.repos);
  const of = (kind: SplitItem["kind"]) => items.filter((i) => i.kind === kind);
  const issues = of("issue"), closed = issues.filter((i) => i.closed).length;
  const known = of("memory").filter((i) => i.known_there).length;
  const cut = of("artifact").filter((i) => i.arrives_as).length;
  const repos = (project.repos ?? []).filter((r) => !theirs?.some((t) => t.url === r.url));
  const tiles: [number, string, string][] = [
    [issues.length, issues.length === 1 ? "Issue" : "Issues", `${issues.length - closed} open, ${closed} closed`],
    [of("memory").length, of("memory").length === 1 ? "Memory" : "Memories", known ? `${known} ${known === 1 ? "is" : "are"} there already` : "All new there"],
    [of("artifact").length, of("artifact").length === 1 ? "Library file" : "Library files", cut ? `${cut} renamed, as the latest version only` : "With all their versions"],
    [of("decision").length, of("decision").length === 1 ? "Decision" : "Decisions", "Copied to its log"],
    [repos.length, repos.length === 1 ? "Repo added" : "Repos added", repos.map((r) => r.name ?? r.url).join(", ") || `${to} has them all`],
  ];
  return (
    <div className="grid grid-cols-[repeat(auto-fit,minmax(150px,1fr))] gap-4" data-testid="merge-totals">
      {tiles.map(([n, label, sub]) => (
        <div key={label} className={cx(panel, "flex flex-col px-4 py-3")} data-testid="merge-total">
          <span className="text-[20px] font-semibold tabular-nums">{n}</span>
          <span>{label}</span>
          {(n > 0 || label === "Repos added") && <Fit lines={2} className="text-dim">{sub}</Fit>}
        </div>
      ))}
    </div>
  );
}

/** Under way, stopped part way, or done. */
function Result({ project, plan, to, running, failed, onApply, onUndone }: {
  project: Project; plan: ProjectTransfer; to: string; running: boolean; failed: string | null; onApply: (t: ProjectTransfer) => Promise<void>; onUndone: (t: ProjectTransfer) => void;
}) {
  const [undoing, setUndoing] = useState(false);
  const merge = !!plan.spec.merge, done = plan.state === "applied" && !running;
  const title = done ? (merge ? `${project.name} is part of ${to} now` : `${to} has the work from ${project.name}`)
    : running ? (merge ? `Merging ${project.name} into ${to}…` : `Handing work to ${to}…`)
    : merge ? `Merging ${project.name} stopped part way` : `Handing work to ${to} stopped part way`;
  const text = done ? (merge ? `${project.name} is archived. You can still read it, and undo the merge from here.` : `The issues are closed here as “Moved to ${to}”, so links to them still work.`)
    : running ? `Everything arrives in ${to} before anything leaves ${project.name}.` : "Finish it, or undo it. Nothing is lost either way.";
  return (
    <section className={cx(panel, "flex flex-col gap-2 px-4 py-3")} data-testid={done ? "transfer-applied" : "transfer-progress"} aria-live="polite">
      <h1 className={cx(heading, "wrap-anywhere")}>{title}</h1>
      <span className="text-dim wrap-anywhere">{text}</span>
      {failed && !done && <Banner tone="danger" title="It did not finish.">{failed}</Banner>}
      {!running && (
        <div className="flex flex-wrap items-center gap-2 pt-1">
          {done ? <ButtonLink className="max-w-full" href={href({ name: "project", id: plan.spec.to })}><Fit>{`Open ${to}`}</Fit></ButtonLink>
            : <Button kind="primary" data-testid="transfer-finish" onClick={() => void onApply(plan)}>{merge ? "Finish the merge" : "Finish it"}</Button>}
          <Button kind="quiet" onClick={() => setUndoing(true)} data-testid="transfer-undo">{merge ? "Undo the merge…" : "Undo…"}</Button>
        </div>
      )}
      <UndoTransferDialog project={project} transfer={plan} to={to} open={undoing} onOpenChange={setUndoing} onUndone={onUndone} />
    </section>
  );
}
