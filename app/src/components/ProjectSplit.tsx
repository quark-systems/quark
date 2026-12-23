// Settings › Lifecycle › Split into teams (quark#614), and what it shares with the review screen:
// asking the coordinator for a plan, and undoing a split.
import React, { useEffect, useState } from "react";
import { api, type Project } from "../api";
import type { ProjectSplit, UndoSplitPreview } from "../api/splits";
import { readDraft, writeDraft } from "../drafts";
import { go, href } from "../nav";
import { listed, plural } from "../splitPlan";
import { addProject, useStore } from "../store";
import { errText } from "../util";
import { Banner, Button, ButtonLink, Dialog, FieldHint } from "../ui";

const ASK = "Plan how to split this project into teams, and write the plan with your propose_split tool, so I can review and apply it in Quark. A document or files are not enough. If you planned this split before, start from that. Put each open issue with the repo it touches, and keep the memories every team needs here.";

/** Asks the coordinator for a plan and opens its conversation. */
export function PlanSplitButton({ project, kind }: { project: Project; kind?: "primary" }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const ask = async () => {
    setBusy(true); setErr(null);
    try {
      await api.sendChat(project.id, ASK, true);
      go({ name: "project", id: project.id });
    } catch (e) { setErr(errText(e)); setBusy(false); }
  };
  return (
    <>
      <Button kind={kind} disabled={busy} onClick={() => void ask()} data-testid="plan-split"
        title="Asks the coordinator to write a plan. Nothing changes until you apply it.">{busy ? "Asking the coordinator…" : "Plan a split…"}</Button>
      {err && <span className="bad small-text" role="alert">{err}</span>}
    </>
  );
}

/** Opens the coordinator's conversation ready to say what to change. A message being written stays. */
export function askToChange(pid: string) {
  const box = `coordinator:${pid}`;
  if (!readDraft(box).trim()) writeDraft(box, "Change the split plan: ");
  go({ name: "project", id: pid });
}

export function ProjectSplitControl({ project }: { project: Project }) {
  const [split, setSplit] = useState<ProjectSplit | null | undefined>(undefined);
  const office = useStore((s) => (project.parent_id ? s.projects[project.parent_id]?.name ?? "a program office" : null));
  useEffect(() => {
    let live = true;
    api.projectSplit(project.id).then((s) => { if (live) setSplit(s); }).catch(() => { if (live) setSplit(null); });
    return () => { live = false; };
  }, [project.id]);
  if (office) return <FieldHint>A team in {office}. Split {office} instead.</FieldHint>;
  if (split === undefined) return null;
  if (split) {
    return (
      <ButtonLink href={href({ name: "split", project: project.id })} data-testid="open-split">
        {split.state === "proposed" ? "Review the plan" : "See the split"}
      </ButtonLink>
    );
  }
  if (project.archived_at) return <FieldHint>Unarchive it to split it.</FieldHint>;
  return <PlanSplitButton project={project} />;
}

/** Undo, saying first what the teams did since that stays behind in them. */
export function UndoSplitDialog({ project, split, open, onOpenChange, onUndone }: {
  project: Project; split: ProjectSplit; open: boolean; onOpenChange: (open: boolean) => void; onUndone: (s: ProjectSplit) => void;
}) {
  const [left, setLeft] = useState<UndoSplitPreview | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    if (!open) return;
    let live = true;
    setLeft(null); setErr(null);
    api.undoSplitPreview(project.id).then((p) => { if (live) setLeft(p); }).catch((e) => { if (live) setErr(errText(e)); });
    return () => { live = false; };
  }, [open, project.id]);
  const teams = split.teams ?? [];
  const since = left?.since ?? [];
  const working = left?.at_work ?? [];
  return (
    <Dialog open={open} onOpenChange={onOpenChange} title="Undo the split?" testid="undo-split" danger
      keep="Keep the teams" action={since.length ? "Undo and leave that work behind" : "Undo the split"} running="Undoing…"
      canAct={!!left && !working.length}
      onAction={async () => {
        const back = await api.undoSplit(project.id, since.length > 0);
        await Promise.all([project.id, ...teams.map((t) => t.project_id)].map((id) => api.project(id).then(addProject).catch(() => undefined)));
        onUndone(back);
      }}>
      <span>{project.name} gets back its issues, memories and library files as they were. {teams.length === 1 ? "The team is" : `The ${teams.length} teams are`} archived, not deleted.</span>
      {!left && !err && <span>Checking what the teams have done since…</span>}
      {err && <Banner tone="danger" title="Quark could not check the teams.">{err}</Banner>}
      {since.map((t) => {
        const did = [t.tasks && plural(t.tasks, "task"), t.issues && plural(t.issues, "new or changed issue")].filter(Boolean) as string[];
        const one = t.tasks + t.issues === 1;
        return (
          <Banner key={t.project_id} tone="warn" title={`${t.name} has done work since.`} testid="undo-since">
            {listed(did)} {one ? "stays" : "stay"} in the archived {t.name} and {one ? "does" : "do"} not come back to {project.name}.
          </Banner>
        );
      })}
      {working.length > 0 && (
        <Banner tone="danger" title={`${plural(working.length, "worker is", "workers are")} still at work.`} testid="undo-at-work">
          Wait for {working.length === 1 ? "it" : "them"} or cancel {working.length === 1 ? "it" : "them"} first: {listed(working)}.
        </Banner>
      )}
    </Dialog>
  );
}
