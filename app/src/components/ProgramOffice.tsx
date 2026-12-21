// Settings › General › Program office (quark#614): put this project under a program office as one
// of its teams, or take it out. Groups are one level deep, so an office has no office of its own.
import React, { useMemo, useState } from "react";
import { api, NotAvailable, Project } from "../api";
import { addProject, useStore } from "../store";
import { errText } from "../util";
import { officeChoices, teamsOf } from "../projectGroups";
import { Select } from "../ui";

const NONE = "";

export function ProgramOffice({ project }: { project: Project }) {
  const projects = useStore((s) => s.projects);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const teams = useMemo(() => teamsOf(projects, project.id), [projects, project.id]);
  const choices = useMemo(() => officeChoices(projects, project.id), [projects, project.id]);

  if (teams.length) {
    return (
      <p className="font-sans text-s text-dim" data-testid="program-office-teams">
        This project is the program office of {teams.length} team{teams.length === 1 ? "" : "s"}: {teams.map((t) => t.name).join(", ")}. A program office can't be a team itself.
      </p>
    );
  }

  const change = async (parent: string) => {
    setBusy(true); setErr(null);
    try {
      const p = await api.setProjectParent(project.id, parent === NONE ? null : parent);
      addProject(p && typeof p === "object" ? { ...project, ...p } : { ...project, parent_id: parent || null });
    } catch (e) {
      setErr(e instanceof NotAvailable ? "Program offices are not available from this Quark yet" : errText(e));
    } finally { setBusy(false); }
  };

  return (
    <div className="flex items-center gap-2.5" data-testid="program-office">
      {err && <span className="font-sans text-s text-red" role="alert">{err}</span>}
      <Select aria-label="Program office" value={project.parent_id ?? NONE} disabled={busy} onValueChange={(v) => void change(v)} testid="program-office-select">
        <option value={NONE}>None</option>
        {choices.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
      </Select>
    </div>
  );
}
