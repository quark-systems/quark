// A team's menu in its program office's Teams list (quark#614): rename the team, or drop it by
// merging it back into the office or making it a project of its own.
import React, { useState } from "react";
import { api, type Project } from "../api";
import { addProject, useStore } from "../store";
import { Dialog, Field, Icon, IconButton, Menu, OptionCards, TextInput } from "../ui";
import { planMerge } from "./ProjectTransfer";

type Way = "merge" | "leave";

export function TeamMenu({ team, office: oid }: { team: Project; office: string }) {
  const office = useStore((s) => s.projects[oid]?.name ?? "the program office");
  const [asking, setAsking] = useState<"rename" | "drop" | null>(null);
  const [name, setName] = useState(team.name);
  const [way, setWay] = useState<Way>("merge");
  const next = name.trim();
  // The menu gives focus back to its button before a dialog takes it.
  const ask = (what: "rename" | "drop") => setTimeout(() => { setName(team.name); setWay("merge"); setAsking(what); }, 0);
  const put = (p: Project | undefined, changed: Partial<Project>) => addProject(p && typeof p === "object" ? { ...team, ...p } : { ...team, ...changed });
  return (
    <>
      <Menu label={`Actions for ${team.name}`} align="end" groups={[
        { actions: [{ label: "Rename…", testid: "team-rename", onSelect: () => ask("rename") }] },
        { actions: [{ label: "Drop this team…", testid: "team-drop", onSelect: () => ask("drop") }] },
      ]} trigger={<IconButton label={`Actions for ${team.name}`} data-testid="team-menu"><Icon name="more" size={16} /></IconButton>} />
      <Dialog open={asking === "rename"} onOpenChange={() => setAsking(null)} title={`Rename ${team.name}`} form keep="Cancel" action="Rename" running="Renaming…" testid="team-rename-dialog"
        canAct={next !== "" && next !== team.name} onAction={async () => put(await api.renameProject(team.id, next), { name: next })}>
        <Field label="Team name"><TextInput value={name} onChange={(e) => setName(e.target.value)} /></Field>
      </Dialog>
      <Dialog open={asking === "drop"} onOpenChange={() => setAsking(null)} title={`Drop ${team.name} as a team?`} form keep="Keep the team" testid="team-drop-dialog"
        action={way === "merge" ? "Review the merge" : "Make it its own project"}
        onAction={async () => {
          if (way === "merge") return planMerge(team.id, oid);
          put(await api.setProjectParent(team.id, null), { parent_id: null });
        }}>
        <OptionCards<Way> name="drop-team" value={way} onChange={setWay} options={[
          { value: "merge", label: `Merge it into ${office}`, description: `${office} takes its issues, memories, library files and decisions, and ${team.name} is archived. You review the merge first.` },
          { value: "leave", label: "Make it its own project", description: `${team.name} keeps everything and carries on without a program office. It no longer reads ${office}'s memories.` },
        ]} />
      </Dialog>
    </>
  );
}
