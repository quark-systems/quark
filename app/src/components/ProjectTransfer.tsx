// Settings › Lifecycle › Hand work to another project, and Merge into another project (quark#614),
// and what they share with the review screen: starting a plan, and undoing one.
import React, { useEffect, useMemo, useState } from "react";
import { api, type Project } from "../api";
import type { ProjectTransfer, UndoTransferPreview } from "../api/transfers";
import { readDraft, writeDraft } from "../drafts";
import { go, href } from "../nav";
import { listed, plural } from "../splitPlan";
import { addProject, useStore } from "../store";
import { errText } from "../util";
import { Banner, Button, ButtonLink, Dialog, Field, FieldHint, Select, TextArea } from "../ui";

/** The projects `pid` can give work to, by name. */
export function useTakers(pid: string): Project[] {
  const projects = useStore((s) => s.projects);
  return useMemo(() => Object.values(projects).filter((p) => p.id !== pid && !p.archived_at && p.status === "ready")
    .sort((a, b) => a.name.localeCompare(b.name)), [projects, pid]);
}

/** Writes the plan to merge `pid` into `to` and opens its review. One being applied is opened as it is. */
export async function planMerge(pid: string, to: string) {
  const now = await api.projectTransfer(pid);
  if (now?.state !== "applying") await api.saveTransfer(pid, { to, merge: true }, now?.revision ?? 0);
  go({ name: "transfer", project: pid });
}

/** Opens the coordinator's conversation ready to say what to change. A message being written stays. */
export function askToChangeTransfer(pid: string, merge?: boolean) {
  const box = `coordinator:${pid}`;
  if (!readDraft(box).trim()) writeDraft(box, merge ? "Change the plan to merge this project: " : "Change what you plan to hand over: ");
  go({ name: "project", id: pid });
}

/** Starts a plan: asks which project, then the coordinator picks the work. A merge takes everything, so its plan opens at once. */
export function PlanTransferButton({ project, merge = false, last }: { project: Project; merge?: boolean; last?: ProjectTransfer | null }) {
  const takers = useTakers(project.id);
  const [open, setOpen] = useState(false);
  const [to, setTo] = useState("");
  const [what, setWhat] = useState("");
  const taker = takers.find((p) => p.id === to);
  if (!takers.length) return <FieldHint>There is no other project yet.</FieldHint>;
  const start = async () => {
    if (!taker) return;
    if (merge) return planMerge(project.id, taker.id);
    const which = what.trim() ? `Hand over: ${what.trim()}` : "Ask me which work if it isn't clear.";
    await api.sendChat(project.id, `Plan what to hand over to the project ${taker.name} (${taker.id}), and write the plan with your propose_transfer tool, so I can review and apply it in Quark. A document or files are not enough. ${which}`, true);
    go({ name: "project", id: project.id });
  };
  return (
    <>
      <Button onClick={() => { setTo(""); setWhat(""); setOpen(true); }} data-testid={merge ? "plan-merge" : "plan-transfer"}>{merge ? "Plan a merge…" : "Plan it…"}</Button>
      <Dialog open={open} onOpenChange={setOpen} form keep="Cancel" testid={merge ? "plan-merge-dialog" : "plan-transfer-dialog"}
        title={merge ? `Merge ${project.name} into another project` : `Hand work from ${project.name} to another project`}
        action={merge ? "Review the merge" : "Ask the coordinator"} canAct={!!taker} onAction={start}>
        <Field label={merge ? "Merge into" : "Hand it to"}>
          <Select value={to} onValueChange={setTo} aria-label={merge ? "Merge into" : "Hand it to"}>
            <option value="" disabled>Choose a project</option>
            {takers.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </Select>
        </Field>
        {!merge && (
          <Field label="What should go? (optional)" hint="Such as a label, an area or a few issues. The coordinator picks what belongs with it.">
            <TextArea rows={2} value={what} onChange={(e) => setWhat(e.target.value)} />
          </Field>
        )}
        <span>Nothing changes until you apply the plan.{last?.state === "applied" && " A new plan means the last one can no longer be undone."}{last?.state === "proposed" && " It replaces the plan there is."}</span>
      </Dialog>
    </>
  );
}

export function ProjectTransferControl({ project, merge = false }: { project: Project; merge?: boolean }) {
  const [plan, setPlan] = useState<ProjectTransfer | null | undefined>(undefined);
  useEffect(() => {
    let live = true;
    api.projectTransfer(project.id).then((t) => { if (live) setPlan(t); }).catch(() => { if (live) setPlan(null); });
    return () => { live = false; };
  }, [project.id]);
  if (plan === undefined) return null;
  const mine = !!plan && !!plan.spec.merge === merge;
  const see = mine && (
    <ButtonLink kind={plan.state === "applied" && !merge ? "quiet" : undefined} href={href({ name: "transfer", project: project.id })} data-testid={merge ? "open-merge" : "open-transfer"}>
      {plan.state === "proposed" ? "Review the plan" : merge ? "See the merge" : "See the last one"}
    </ButtonLink>
  );
  if (project.archived_at) return see || <FieldHint>Unarchive it first.</FieldHint>;
  if (plan?.state === "applying" && !mine) return <FieldHint>{merge ? "Finish handing work over first." : "Finish the merge first."}</FieldHint>;
  if (mine && (plan.state !== "applied" || merge)) return see;
  return <span className="flex flex-wrap items-center justify-end gap-2">{see}<PlanTransferButton project={project} merge={merge} last={plan} /></span>;
}

/** Undo, saying first what comes back changed, what stays, and what is in the way. */
export function UndoTransferDialog({ project, transfer, to, open, onOpenChange, onUndone }: {
  project: Project; transfer: ProjectTransfer; to: string; open: boolean; onOpenChange: (open: boolean) => void; onUndone: (t: ProjectTransfer) => void;
}) {
  const merge = !!transfer.spec.merge;
  const [left, setLeft] = useState<UndoTransferPreview | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    if (!open) return;
    let live = true;
    setLeft(null); setErr(null);
    api.undoTransferPreview(project.id).then((p) => { if (live) setLeft(p); }).catch((e) => { if (live) setErr(errText(e)); });
    return () => { live = false; };
  }, [open, project.id]);
  const changed = left?.changed ?? [], blocked = left?.blocked ?? [], repos = left?.repos_stay ?? [];
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title={merge ? "Undo the merge?" : "Take the work back?"} testid="undo-transfer"
      keep={merge ? "Keep them merged" : `Leave it in ${to}`} action={merge ? "Undo the merge" : "Take it back"} running="Undoing…"
      canAct={!!left && !blocked.length}
      onAction={async () => {
        const back = await api.undoTransfer(project.id);
        await Promise.all([project.id, transfer.spec.to].map((id) => api.project(id).then(addProject).catch(() => undefined)));
        onUndone(back);
      }}>
      <span>
        {merge ? `${project.name} opens again with its issues, memories and library files` : `${project.name} gets back what it handed over`}, and the work {to} did on them since comes back too{changed.length ? `: ${plural(changed.length, "issue")} changed.` : "."}
      </span>
      {repos.length > 0 && <span>{to} keeps the {repos.length === 1 ? "repo" : "repos"} {listed(repos)}. Remove {repos.length === 1 ? "it" : "them"} in Settings if it no longer needs {repos.length === 1 ? "it" : "them"}.</span>}
      {!left && !err && <span>Checking what has been done since…</span>}
      {err && <Banner tone="danger" title={`Quark could not check ${to}.`}>{err}</Banner>}
      {blocked.length > 0 && <Banner tone="danger" title="In the way." testid="undo-blocked">{blocked.join(". ")}.</Banner>}
    </Dialog>
  );
}
