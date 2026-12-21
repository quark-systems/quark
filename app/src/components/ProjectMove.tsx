// Project Settings › Where this project runs (quark#614). On Local in the desktop app it offers
// Move to Quark Cloud: pick one of your Clusters, see what goes and what preflight found, then
// move. A project with a split plan (its workspace's export/teams/) can move as its teams and their
// program office instead. A moved project shows where it went, with Open on Quark Cloud, Move back
// (whole moves only) and Undo move. The words are Local, Quark Cloud and your Cluster.
import React, { useEffect, useState } from "react";
import { api, connectionKind, type MovePreview, type Project, type ProjectMove, type SplitPlan } from "../api";
import { switchTo } from "../connections";
import { canMove, moveBack, movedAsSplit, moveTargets, moveTo, targetOf, undoMove, unfinished } from "../projectMove";
import { inGroup } from "../projectGroups";
import { addProject, useStore } from "../store";
import { errText } from "../util";
import { Banner, Button, FieldHint, Select } from "../ui";

function useAction() {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const run = async (f: () => Promise<void>) => {
    setBusy(true); setErr(null);
    try { await f(); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return { busy, err, setErr, run };
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What a move takes, in one line. */
export function moveSummary(p: MovePreview): string {
  const c = p.targets[0]?.counts;
  if (!c) return "Nothing to move.";
  const parts = [
    plural(c.open_issues, "open issue"),
    plural(c.memories, "memory", "memories"),
    plural(c.open_decisions, "open decision"),
    plural(c.artifacts, "library item"),
  ];
  return `Moves its settings, instructions and dispatch rules, ${parts.join(", ")}, and its history of ${plural(c.decisions, "decision")}.`;
}

/** One line per project a move as teams makes, the program office marked. */
export function splitLines(p: MovePreview, parent?: string | null): string[] {
  return p.targets.map((t) => {
    const c = t.counts;
    const what = [plural(c.open_issues, "open issue"), plural(c.memories, "memory", "memories"), plural(c.artifacts, "library item")];
    if (c.open_decisions) what.push(plural(c.open_decisions, "open decision"));
    return `${t.name}${t.name === parent ? " (program office)" : ""}: ${what.join(", ")}`;
  });
}

export function ProjectMoveSection({ project }: { project: Project }) {
  const [move, setMove] = useState<ProjectMove | null | undefined>(undefined);
  useEffect(() => {
    let live = true;
    api.projectMove(project.id).then((m) => { if (live) setMove(m); }).catch(() => { if (live) setMove(null); });
    return () => { live = false; };
  }, [project.id, project.archived_at]);

  const kind = connectionKind();
  if (kind !== "local") {
    return <FieldHint>Runs on {kind === "cloud" ? "your Cluster" : "this hosted workspace"}. To bring it back to Local, use Move back in the desktop app on Local.</FieldHint>;
  }
  if (move === undefined) return null;
  if (move && !move.returned_at) return <Moved project={project} move={move} onUndone={setMove} />;
  return <MoveOffer project={project} onMoved={setMove} />;
}

function Moved({ project, move, onUndone }: { project: Project; move: ProjectMove; onUndone: (m: ProjectMove) => void }) {
  const undo = useAction();
  const back = useAction();
  const target = targetOf(move);
  const when = new Date(move.moved_at).toLocaleString();
  const split = movedAsSplit(move);
  return (
    <div className="flex flex-col gap-3" data-testid="project-moved">
      <Banner tone="info" title={split ? `Moved to ${target?.name ?? "Quark Cloud"} as ${move.targets!.length} projects` : `Moved to ${target?.name ?? "Quark Cloud"}`}
        action={target ? <Button onClick={() => switchTo(target)} data-testid="open-moved-project">Open on Quark Cloud</Button> : undefined}>
        On {when}{split ? ` as ${move.targets!.map((t) => t.name).join(", ")}` : ""}. This copy is frozen: its coordinator is stopped and nothing here changes.
      </Banner>
      {!split && <div className="set-row">
        <Button disabled={back.busy || undo.busy || !target} data-testid="move-back"
          onClick={() => void back.run(async () => {
            const m = await moveBack(project.id, target!);
            addProject(await api.project(project.id));
            onUndone(m);
          })}>
          {back.busy ? "Moving back…" : "Move back"}
        </Button>
        <span className="dim">{target
          ? "Brings the project back here with the work done on your Cluster since the move, and archives the copy there. Wait for its workers to reach review first."
          : "Sign in to the Quark Cloud it moved to, to move it back."}</span>
      </div>}
      {back.err && <div className="set-error" role="alert">{back.err}</div>}
      <div className="set-row">
        <Button kind="quiet" disabled={undo.busy || back.busy || !target} data-testid="undo-move"
          onClick={() => void undo.run(async () => {
            const back = await undoMove(project.id, target!);
            addProject(await api.project(project.id));
            onUndone(back);
          })}>
          {undo.busy ? "Undoing…" : "Undo move"}
        </Button>
        <span className="dim">{!target
          ? "Sign in to the Quark Cloud it moved to, to undo the move."
          : split
            ? "Archives the projects it became on your Cluster and brings this one back here. Work done there since the move stays there."
            : "Archives the copy on your Cluster and brings the project back here. Work done there since the move stays there."}</span>
      </div>
      {undo.err && <div className="set-error" role="alert">{undo.err}</div>}
    </div>
  );
}

function MoveOffer({ project, onMoved }: { project: Project; onMoved: (m: ProjectMove) => void }) {
  const targets = moveTargets();
  const [open, setOpen] = useState(false);
  const [to, setTo] = useState(targets[0]?.id ?? "");
  const [preview, setPreview] = useState<MovePreview | null>(null);
  const [plan, setPlan] = useState<SplitPlan | null | undefined>(undefined);
  const [asTeams, setAsTeams] = useState(true);
  const load = useAction();
  const go = useAction();
  const [note, setNote] = useState<string | null>(null);
  const split = plan && asTeams ? plan.spec : null;
  const group = useStore((s) => inGroup(s.projects, project.id));

  useEffect(() => {
    if (!open) return;
    void load.run(async () => {
      const p = plan === undefined ? await api.splitPlan(project.id) : plan;
      if (plan === undefined) setPlan(p);
      setPreview(null);
      setPreview(await api.movePreview(project.id, p && asTeams ? p.spec : null));
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, project.id, asTeams]);

  if (!canMove()) return <FieldHint>Runs on Local. Moving it to Quark Cloud is done from the desktop app.</FieldHint>;
  if (group) return <FieldHint>{group}</FieldHint>;
  if (!open) {
    return (
      <div className="set-row">
        <Button onClick={() => setOpen(true)} disabled={targets.length === 0} data-testid="move-project">Move to Quark Cloud…</Button>
        <span className="dim">{targets.length
          ? "Runs on Local. Moving it sends it to your Cluster and freezes this copy."
          : "Runs on Local. Sign in to Quark Cloud first to move it to your Cluster."}</span>
      </div>
    );
  }

  const target = targets.find((c) => c.id === to) ?? null;
  const checks = preview?.checks ?? [];
  const blocked = checks.some((c) => c.level === "block");
  const busyWorkers = checks.some((c) => c.code === "workers_running");
  const run = () => go.run(async () => {
    setNote(null);
    const r = await moveTo(project.id, target!, split);
    const why = unfinished(r);
    if (why) { setNote(why); return; }
    addProject(await api.project(project.id));
    onMoved(r.moved!);
  });

  return (
    <div className="flex flex-col gap-3" data-testid="move-wizard">
      {targets.length > 1 && (
        <Select value={to} onValueChange={setTo} aria-label="Move to" testid="move-target">
          {targets.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
        </Select>
      )}
      {plan && (
        <Select value={asTeams ? "teams" : "one"} onValueChange={(v) => setAsTeams(v === "teams")} aria-label="Move as" testid="move-as">
          <option value="teams">As {plural(plan.spec.targets.length - (plan.spec.parent ? 1 : 0), "team")}{plan.spec.parent ? ` and ${plan.spec.parent}` : ""} (its split plan)</option>
          <option value="one">As one project</option>
        </Select>
      )}
      {load.busy && <FieldHint>Checking what moves…</FieldHint>}
      {load.err && <div className="set-error" role="alert">{load.err}</div>}
      {preview && !split && <FieldHint>{moveSummary(preview)} No sign-in or key moves: connect your agents on your Cluster.</FieldHint>}
      {preview && split && (
        <div className="flex flex-col gap-1" data-testid="move-teams">
          <FieldHint>Makes these projects on your Cluster{split.parent ? `, the teams under ${split.parent}` : ""}. Each takes its settings, instructions, issues, memories and library items; links between their issues are kept. No sign-in or key moves: connect your agents on your Cluster.</FieldHint>
          <ul className="flex flex-col gap-1">
            {splitLines(preview, split.parent).map((l) => <li key={l}>{l}</li>)}
          </ul>
          {(plan!.shared_memories > 0 || plan!.shared_artifacts > 0) && (
            <FieldHint>{[plan!.shared_memories > 0 && plural(plan!.shared_memories, "memory", "memories"), plan!.shared_artifacts > 0 && plural(plan!.shared_artifacts, "library item")].filter(Boolean).join(" and ")} several teams list go to {split.parent ?? "this project"}.</FieldHint>
          )}
        </div>
      )}
      {checks.length > 0 && (
        <ul className="flex flex-col gap-1" data-testid="move-checks">
          {checks.map((c, i) => (
            <li key={i} className={c.level === "block" ? "bad" : "dim"}>{c.message}</li>
          ))}
        </ul>
      )}
      {preview?.left_behind && preview.left_behind.memories > 0 && (
        <FieldHint>{plural(preview.left_behind.memories, "memory", "memories")} about this computer stay here.</FieldHint>
      )}
      {note && <Banner tone="neutral" title="Not moved yet">{note}</Banner>}
      <div className="set-row">
        <Button disabled={!preview || blocked || busyWorkers || !target || go.busy} onClick={() => void run()} data-testid="move-confirm">
          {go.busy ? `Moving to ${target?.name ?? "your Cluster"}…` : split ? `Move as ${plural(split.targets.length, "project")} to ${target?.name ?? "your Cluster"}` : `Move to ${target?.name ?? "your Cluster"}`}
        </Button>
        <Button kind="quiet" disabled={go.busy} onClick={() => { setOpen(false); setPreview(null); setNote(null); }}>Cancel</Button>
      </div>
      {busyWorkers && <FieldHint>Workers still at work must reach review or be cancelled before the move.</FieldHint>}
      {go.err && <div className="set-error" role="alert">{go.err}</div>}
    </div>
  );
}
