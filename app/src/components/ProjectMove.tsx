// Project Settings › Where this project runs (quark#614). On Local in the desktop app it offers
// Move to Quark Cloud: pick one of your Clusters, see what goes and what preflight found, then
// move. A program office and its teams move together, whichever of them you start from; a team can be
// taken out first to move alone. A moved project shows where it went, with Open on Quark Cloud, Move
// back and Undo move, which take the whole group. The words are Local, Quark Cloud and your Cluster.
import React, { useEffect, useMemo, useState } from "react";
import { api, connectionKind, type MovePreview, type Project, type ProjectMove } from "../api";
import { switchTo } from "../connections";
import { canMove, moveBack, movedAsSplit, moveTargets, moveTo, targetOf, undoMove, unfinished } from "../projectMove";
import { groupOf } from "../projectGroups";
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

/** One line per project of a group, the program office marked. */
export function groupLines(p: MovePreview, office: string): string[] {
  return p.targets.map((t) => {
    const c = t.counts;
    const what = [plural(c.open_issues, "open issue"), plural(c.memories, "memory", "memories"), plural(c.artifacts, "library item")];
    if (c.open_decisions) what.push(plural(c.open_decisions, "open decision"));
    return `${t.name}${t.project_id === office ? " (program office)" : ""}${t.archived ? " (archived)" : ""}: ${what.join(", ")}`;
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
  const office = useStore((s) => (move.group ? s.projects[move.group]?.name ?? "its program office" : null));
  return (
    <div className="flex flex-col gap-3" data-testid="project-moved">
      <Banner tone="info" title={split ? `Moved to ${target?.name ?? "Quark Cloud"} as ${move.targets!.length} projects` : `Moved to ${target?.name ?? "Quark Cloud"}`}
        action={target ? <Button onClick={() => switchTo(target)} data-testid="open-moved-project">Open on Quark Cloud</Button> : undefined}>
        On {when}{split ? ` as ${move.targets!.map((t) => t.name).join(", ")}` : ""}{office ? ` with ${office} and all its teams` : ""}. This copy is frozen: its coordinator is stopped and nothing here changes.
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
          ? office
            ? `Brings ${office} and all its teams back here with the work done on your Cluster since the move, and archives the copies there. Wait for their workers to reach review first.`
            : "Brings the project back here with the work done on your Cluster since the move, and archives the copy there. Wait for its workers to reach review first."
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
          : office
            ? `Archives ${office} and all its teams on your Cluster and brings them back here. Work done there since the move stays there.`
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
  const load = useAction();
  const go = useAction();
  const [note, setNote] = useState<string | null>(null);
  const out = useAction();
  const unlink = useAction();
  const projects = useStore((s) => s.projects);
  const group = useMemo(() => groupOf(projects, project.id), [projects, project.id]);
  // Leaving the group, or an office that has only archived teams, changes what the preview holds.
  const grouped = !!group;
  const several = (preview?.targets.length ?? 0) > 1;

  useEffect(() => {
    if (!open) return;
    void load.run(async () => {
      setPreview(null);
      setPreview(await api.movePreview(project.id));
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, project.id, grouped]);

  if (!canMove()) return <FieldHint>Runs on Local. Moving it to Quark Cloud is done from the desktop app.</FieldHint>;
  if (!open) {
    return (
      <div className="set-row">
        <Button onClick={() => setOpen(true)} disabled={targets.length === 0} data-testid="move-project">Move to Quark Cloud…</Button>
        <span className="dim">{targets.length
          ? group
            ? `Runs on Local. It moves with its program office and the other teams: ${group.office.name} and ${plural(group.teams.length, "team")}.`
            : "Runs on Local. Moving it sends it to your Cluster and freezes this copy."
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
    const r = await moveTo(project.id, target!);
    const why = unfinished(r);
    if (why) { setNote(why); return; }
    addProject(await api.project(project.id));
    onMoved(r.moved!);
  });

  return (
    <div className="flex flex-col gap-3" data-testid="move-wizard">
      {targets.length > 1 && (
        <Select value={to} onValueChange={setTo} aria-label="Move to" testid="move-target" person>
          {targets.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
        </Select>
      )}
      {group && project.id !== group.office.id && (
        <div className="set-row" data-testid="move-group">
          <span className="dim">{project.name} is a team in {group.office.name}, so {group.office.name} and all its teams move together. To move it alone, take it out first: it loses {group.office.name}'s shared memory, library and handoffs.</span>
          <Button kind="quiet" disabled={out.busy || go.busy} data-testid="leave-group"
            onClick={() => void out.run(async () => addProject(await api.setProjectParent(project.id, null)))}>
            Take out of {group.office.name}
          </Button>
        </div>
      )}
      {out.err && <div className="set-error" role="alert">{out.err}</div>}
      {load.busy && <FieldHint>Checking what moves…</FieldHint>}
      {load.err && <div className="set-error" role="alert">{load.err}</div>}
      {preview && !several && <FieldHint>{moveSummary(preview)} No sign-in or key moves: connect your agents on your Cluster.</FieldHint>}
      {preview && several && (
        <div className="flex flex-col gap-1" data-testid="move-teams">
          <FieldHint>Moves {plural(preview.targets.length, "project")} together, with their settings, instructions, issues, memories and library items, and the links between their issues. No sign-in or key moves: connect your agents on your Cluster.</FieldHint>
          <ul className="flex flex-col gap-1">
            {groupLines(preview, group?.office.id ?? project.id).map((l) => <li key={l}>{l}</li>)}
          </ul>
        </div>
      )}
      {checks.length > 0 && (
        <ul className="flex flex-col gap-1" data-testid="move-checks">
          {checks.map((c, i) => (
            <li key={i} className={c.level === "block" ? "bad" : "dim"}>{c.message}</li>
          ))}
        </ul>
      )}
      {checks.some((c) => c.code === "linked_outside") && (
        <div className="set-row">
          <Button disabled={unlink.busy || go.busy} data-testid="remove-outside-links"
            onClick={() => void unlink.run(async () => {
              await api.removeOutsideLinks(project.id);
              setPreview(await api.movePreview(project.id));
            })}>
            Remove these links
          </Button>
          <span className="dim">Those issues stop waiting. Each gets a comment naming what it waited for.</span>
        </div>
      )}
      {unlink.err && <div className="set-error" role="alert">{unlink.err}</div>}
      {preview?.left_behind && preview.left_behind.memories > 0 && (
        <FieldHint>{plural(preview.left_behind.memories, "memory", "memories")} about this computer stay here.</FieldHint>
      )}
      {note && <Banner tone="neutral" title="Not moved yet">{note}</Banner>}
      <div className="set-row">
        <Button disabled={!preview || blocked || busyWorkers || !target || go.busy} onClick={() => void run()} data-testid="move-confirm" data-person-text="1">
          {go.busy ? `Moving to ${target?.name ?? "your Cluster"}…` : preview && several ? `Move ${plural(preview.targets.length, "project")} to ${target?.name ?? "your Cluster"}` : `Move to ${target?.name ?? "your Cluster"}`}
        </Button>
        <Button kind="quiet" disabled={go.busy} onClick={() => { setOpen(false); setPreview(null); setNote(null); }}>Cancel</Button>
      </div>
      {busyWorkers && <FieldHint>Workers still at work must reach review or be cancelled before the move.</FieldHint>}
      {go.err && <div className="set-error" role="alert">{go.err}</div>}
    </div>
  );
}
