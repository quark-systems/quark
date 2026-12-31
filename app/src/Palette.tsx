import { onCluster } from "./cloud";
import React, { useEffect } from "react";
import { Command } from "cmdk";
import { canSwitch } from "./connections";
import { go, useRoute } from "./nav";
import { runCommand } from "./components/CoordinatorCommand";
import { COMMANDS, commandLabel, HINTS } from "./commands";
import { useLabels } from "./persona";
import { useCapabilities, useStore } from "./store";
import { stateMeta } from "./util";
import { setThemePreference, themePreference, ThemePreference } from "./theme";
import { BeadText } from "./ui/BeadText";
import { useShowHidden } from "./shell/reveal";
import { probeAuditAccess, useAuditAccess } from "./auditAccess";
import { probeWebSearchOffered, useWebSearchOffered } from "./webSearchOffer";
import { SHIFT } from "./shell/askContext";
import { toggleQuickAsk } from "./shell/QuickAsk";
import { ProjectLabel, projectName } from "./ui";
import { officeOf, teamsOf } from "./projectGroups";

export function Palette({ onClose }: { onClose: () => void }) {
  const caps = useCapabilities();
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);
  const decisions = useStore((s) => s.decisions);
  const prs = useStore((s) => s.pullRequests);
  const proposals = useStore((s) => s.memoryProposals);
  const toReview = (pid: string) => Object.values(proposals).filter((m) => m.project_id === pid && m.state === "proposed").length;
  const showHidden = useShowHidden();
  // The palette only mounts when opened, so this settings probe on opening
  // is the light check that keeps the Audit log out of search for non-admins.
  const auditCan = useAuditAccess();
  const webSearchCan = useWebSearchOffered();
  useEffect(() => { void probeAuditAccess(); void probeWebSearchOffered(); }, []);
  // A hidden project stays out of the palette too, or its name would surface in search.
  const listed = Object.values(projects).filter((p) => !p.hidden || showHidden);

  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    return () => { prev?.focus?.(); };
  }, []);

  const route = useRoute();
  // The project you are in, whose coordinator the commands go to.
  const here = route.name === "project" ? route.id : "project" in route && typeof route.project === "string" ? route.project : null;
  const l = useLabels(here);

  const pick = (fn: () => void) => { fn(); onClose(); };
  const pname = (id: string) => projectName(projects, id);
  const open = Object.values(decisions).filter((d) => d.state === "open").sort((a, b) => a.opened_at.localeCompare(b.opened_at));
  const openPrs = Object.values(prs).filter((p) => p.state === "open" || p.state === "draft")
    .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? ""));
  const sortedTasks = Object.values(tasks).sort((a, b) => b.updated_at.localeCompare(a.updated_at));

  return (
    <div className="palette-overlay" onMouseDown={onClose}>
      <div onMouseDown={(e) => e.stopPropagation()}>
        <Command label="Command palette" loop onKeyDown={(e) => { if (e.key === "Escape") { e.preventDefault(); onClose(); } }}>
          <Command.Input autoFocus placeholder="Jump to a project, task, decision or pull request…" />
          <Command.List>
            <Command.Empty>No results.</Command.Empty>
            <Command.Group heading="Go to">
              <Command.Item value="all projects" onSelect={() => pick(() => go({ name: "projects" }))}>All projects</Command.Item>
              <Command.Item value="new project create" onSelect={() => pick(() => go({ name: "new" }))}>New project</Command.Item>
              <Command.Item value="quick ask side chat question" onSelect={() => pick(() => window.setTimeout(toggleQuickAsk))}>Quick ask<span className="sub">{SHIFT}K · a side chat about what's on screen</span></Command.Item>
              {caps.import && <Command.Item value="import projects firstmate" onSelect={() => pick(() => go({ name: "import" }))}>Import projects</Command.Item>}
              <Command.Item value="inbox needs you waiting answer" onSelect={() => pick(() => go({ name: "inbox" }))}>
                Inbox<span className="sub">{open.length} {open.length === 1 ? "decision" : "decisions"} open</span>
              </Command.Item>
              <Command.Item value="decision log answered rules" onSelect={() => pick(() => go({ name: "decisionlog" }))}>Decision log</Command.Item>
              <Command.Item value="pull requests pr center" onSelect={() => pick(() => go({ name: "prs" }))}>Pull requests</Command.Item>
              <Command.Item value="accounts agents logins pools quota" onSelect={() => pick(() => go({ name: "accounts" }))}>{onCluster() ? "Your agents" : "Accounts"}</Command.Item>
              {canSwitch() && <Command.Item value="connections switch cloud sign in address this computer" onSelect={() => pick(() => go({ name: "connections" }))}>Connections</Command.Item>}
              <Command.Item value="dispatch app-wide rules tiers agents defaults" onSelect={() => pick(() => go({ name: "defaults" }))}>Dispatch</Command.Item>
              {webSearchCan === true && <Command.Item value="web search search provider tavily exa settings opencode workers" onSelect={() => pick(() => go({ name: "defaults", tab: "websearch" }))}>Web search</Command.Item>}
              <Command.Item value="about quark version build commit what changed" onSelect={() => pick(() => go({ name: "about" }))}>About Quark</Command.Item>
              <Command.Item value="component catalogue design system ui parts" onSelect={() => pick(() => go({ name: "catalogue" }))}>Component catalogue</Command.Item>
              {auditCan && <Command.Item value="audit log admin who did what actions" onSelect={() => pick(() => go({ name: "auditlog" }))}>Audit log</Command.Item>}
            </Command.Group>
            {here && projects[here] && (
              <Command.Group heading={`Ask the ${l.role("coordinator")}`}>
                {COMMANDS.map((c) => (
                  <Command.Item key={c} value={`${commandLabel(l, c)} ${c.replace("_", " ")} ${HINTS[c]}`}
                    onSelect={() => pick(() => { go({ name: "project", id: here }); void runCommand(here, c).catch((e) => console.warn("command", e)); })}>
                    {commandLabel(l, c)}<span className="sub">{HINTS[c]}</span>
                  </Command.Item>
                ))}
              </Command.Group>
            )}
            <Command.Group heading="Appearance">
              {(["system", "dark", "light"] as ThemePreference[]).map((t) => (
                <Command.Item key={t} value={`theme ${t} appearance color scheme`} onSelect={() => pick(() => setThemePreference(t))}>
                  {t === "system" ? "Appearance: System" : t === "dark" ? "Appearance: Dark" : "Appearance: Light"}
                  {themePreference() === t && <span className="sub">current</span>}
                </Command.Item>
              ))}
            </Command.Group>
            {open.length > 0 && (
              <Command.Group heading="Open decisions">
                {open.map((d) => (
                  <Command.Item key={d.id} value={`decision ${d.question} ${pname(d.project_id)} ${d.id}`} onSelect={() => pick(() => go({ name: "inbox", id: d.id }))}>
                    <span className="ellipsis"><BeadText text={d.question} project={d.project_id} /></span>
                    <span className="sub"><ProjectLabel project={d.project_id} size="sm" /></span>
                  </Command.Item>
                ))}
              </Command.Group>
            )}
            <Command.Group heading="Projects">
              {listed.map((p) => (
                <Command.Item key={p.id} value={`project ${p.name} ${officeOf(projects, p.id)?.name ?? ""} ${p.id}`} onSelect={() => pick(() => go({ name: "project", id: p.id }))}>
                  <ProjectLabel project={p.id} /><span className="sub">{officeOf(projects, p.id) ? `Team of ${officeOf(projects, p.id)!.name}` : teamsOf(projects, p.id).length ? "Program office" : p.goal ?? ""}</span>
                </Command.Item>
              ))}
            </Command.Group>
            <Command.Group heading="Memory">
              {listed.map((p) => (
                <Command.Item key={p.id} value={`memory learnings review ${p.name} ${p.id}`} onSelect={() => pick(() => go({ name: "memory", project: p.id }))}>
                  <span className="ellipsis">Memory: {p.name}</span>
                  <span className="sub">{toReview(p.id)} to review</span>
                </Command.Item>
              ))}
            </Command.Group>
            <Command.Group heading="Issues">
              {listed.map((p) => (
                <Command.Item key={p.id} value={`issues beads bugs ${p.name} ${p.id}`} onSelect={() => pick(() => go({ name: "issues", project: p.id }))}>
                  <span className="ellipsis">Issues: {p.name}</span>
                </Command.Item>
              ))}
            </Command.Group>
            <Command.Group heading="Dispatch">
              {listed.map((p) => (
                <Command.Item key={p.id} value={`dispatch rules agents ${p.name} ${p.id}`} onSelect={() => pick(() => go({ name: "settings", project: p.id, group: "dispatch" }))}>
                  <span className="ellipsis">Dispatch: {p.name}</span>
                </Command.Item>
              ))}
            </Command.Group>
            {openPrs.length > 0 && (
              <Command.Group heading="Pull requests">
                {openPrs.map((p) => (
                  <Command.Item key={p.id} value={`pr ${p.title ?? ""} ${p.repo}#${p.number} ${pname(p.project_id)}`} onSelect={() => pick(() => go({ name: "pr", id: p.id }))}>
                    <span className="mono faint">⇄</span><span className="ellipsis">{p.title ?? `${p.repo}#${p.number}`}</span>
                    <span className="sub">{p.repo}#{p.number}</span>
                  </Command.Item>
                ))}
              </Command.Group>
            )}
            <Command.Group heading="Tasks">
              {sortedTasks.map((t) => (
                <Command.Item key={t.id} value={`task ${t.title} ${pname(t.project_id)} ${t.id}`} onSelect={() => pick(() => go({ name: "task", id: t.id }))}>
                  <span className="ellipsis"><BeadText text={t.title} project={t.project_id} /></span>
                  <span className="sub"><ProjectLabel project={t.project_id} size="sm" /> · {stateMeta(t.state).label}</span>
                </Command.Item>
              ))}
            </Command.Group>
          </Command.List>
        </Command>
      </div>
    </div>
  );
}
