// A project's Settings: seven groups listed down the left in the order a project is set up, one
// group shown at a time. The search box looks through every setting by what it does and the words
// people use for it, suggests sections and settings to jump to, and filters the page; the chips
// narrow it to what changed, what needs attention, or what commits to the project repo. Each group
// and setting has its own link (#/p/<id>/settings/<group>/<setting>), so a link opens the group
// with that setting outlined.
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, NotAvailable, ProjectAutomation, ProjectCloudAccount, ProjectSettings } from "../../api";
import { go, href } from "../../nav";
import { useProjectPersona } from "../../persona";
import { addProject, useStore } from "../../store";
import { errText } from "../../util";
import { Unavailable } from "../../components/Unavailable";
import { Badge, Button, FilterChip, FormError, Highlight, Icon, SearchBox, SearchSuggestion, SectionNav, SettingGroup } from "../../ui";
import { FILTERS, Filter, GROUPS, GroupId, groupOf, isGroup, passes, SETTINGS, settingById, SettingDef, suggest, visible } from "./registry";
import { probeWebSearchOffered, useWebSearchOffered } from "../../webSearchOffer";
import { SettingRowFor, SettingsCtx } from "./rows";
import { cloudAccountState, hasCloudChoice, settingStates } from "./states";
import "../dashboard/settings.css";

export function SettingsPage({ project: pid, group: groupParam, setting }: { project: string; group?: string; setting?: string }) {
  const project = useStore((s) => s.projects[pid]);
  const connected = useStore((s) => s.connected);
  // A same-sign-in start resets the store briefly, so the Project is absent for a
  // moment: keep the last one seen while the store has not loaded again, so the
  // rows (and what is typed in them) stay put. Once `connected` is true the store
  // has loaded again (start() opens the stream only after its snapshots), so a
  // Project that is still absent is really gone.
  const lastProject = useRef(project);
  if (project) lastProject.current = project;
  const shownProject = project ?? (connected ? undefined : lastProject.current);
  const persona = useProjectPersona(pid);
  // A setting's link names its group; an older link may name the group it used to be in, so the setting wins.
  const linked = setting ? settingById(setting) : undefined;
  const group: GroupId = linked ? linked.group : isGroup(groupParam) ? groupParam : "general";

  const [settings, setSettings] = useState<ProjectSettings | null>(null);
  const [automation, setAutomation] = useState<ProjectAutomation | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const reload = () => {
    setLoadErr(null);
    return api.projectSettings(pid).then(setSettings)
      .catch((e) => { if (e instanceof NotAvailable) setUnavailable(true); else setLoadErr(errText(e)); });
  };
  const reloadAutomation = () => api.projectAutomation(pid).then(setAutomation).catch(() => undefined);
  // Only Quark Cloud has cloud accounts, and only some people may use one: with nothing to pick, the setting is left out.
  const [cloud, setCloud] = useState<ProjectCloudAccount | null>(null);
  const reloadCloud = () => api.projectCloudAccount(pid).then((c) => setCloud(hasCloudChoice(c) ? c : null)).catch(() => setCloud(null));
  useEffect(() => { void reload(); void reloadAutomation(); void reloadCloud(); }, [pid, connected]);
  const webSearchOffered = useWebSearchOffered();
  useEffect(() => { void probeWebSearchOffered(); }, []);

  // Events carry no started_by/accountable, so a Project first learned of
  // through one has neither until asked. Once per opening, ask for this one;
  // show loading (not "Not known") until the answer is there.
  const [attributionAsking, setAttributionAsking] = useState(false);
  const askedRef = useRef<string | null>(null);
  useEffect(() => {
    if (!project || project.started_by !== undefined || project.accountable !== undefined || askedRef.current === pid) return;
    askedRef.current = pid;
    setAttributionAsking(true);
    api.project(pid).then(addProject).catch(() => undefined).finally(() => setAttributionAsking(false));
  }, [pid, project]);

  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>("all");
  const search = useRef<HTMLInputElement>(null);
  // Opening a group or a setting by any link shows it, not the search that led there.
  useEffect(() => { setQuery(""); setFilter("all"); }, [groupParam, setting]);
  // "/" anywhere outside a text box goes to the search box.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      if (t && (t.closest("input, textarea, select, [contenteditable=true], [role=combobox]"))) return;
      e.preventDefault(); search.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const states = useMemo(() => (shownProject ? { ...settingStates(shownProject, settings, automation, persona), ...cloudAccountState(cloud) } : {}), [shownProject, settings, automation, persona, cloud]);

  if (!shownProject) {
    return <div className="empty">{connected ? "This project does not exist on the daemon." : "Waiting for the daemon…"}</div>;
  }

  const results = query.trim() !== "" || filter !== "all";
  const availableSettings = SETTINGS.filter((d) => (d.id !== "cloud-account" || cloud) && (d.id !== "web-search" || webSearchOffered === true));
  const shown = results ? visible(query, filter, states, availableSettings) : availableSettings.filter((d) => d.group === group);
  const byGroup = (g: GroupId) => shown.filter((d) => d.group === g);
  const matching = visible(query, "all", states, availableSettings);
  const count = (f: Filter) => matching.filter((d) => passes(d, states[d.id], f)).length;

  const ctx: SettingsCtx = {
    pid, project: shownProject, settings, setSettings, reload, automation, setAutomation, reloadAutomation, cloud, setCloud, inGroup: !results, attributionAsking,
  };
  const clear = () => { setQuery(""); setFilter("all"); };
  const jump = (g: GroupId, s?: string) => { clear(); go({ name: "settings", project: pid, group: g, ...(s ? { setting: s } : {}) }); };

  const suggestions: SearchSuggestion[] = suggest(query, states, availableSettings).map((x) => x.kind === "group"
    ? { id: `group:${x.group.id}`, kind: "Section", label: <Highlight text={x.group.label} query={query} />, detail: x.group.question }
    : { id: `setting:${x.setting.id}`, kind: "Setting", label: <Highlight text={x.setting.title} query={query} />, detail: groupOf(x.setting.group).label });
  const pick = (id: string) => {
    const [kind, key] = id.split(":");
    if (kind === "group" && isGroup(key)) jump(key);
    else { const d = settingById(key, availableSettings); if (d) jump(d.group, d.id); }
  };

  const tags = (d: SettingDef) => {
    const st = states[d.id];
    const bits = [
      st?.attention && <span key="a" className="font-sans text-s text-danger-fg" data-testid="setting-attention">{st.attention}</span>,
      st?.changed && <Badge key="c" tone="action" testid="setting-changed">Changed</Badge>,
      d.commits && <Badge key="r" testid="setting-commits">Commits to project repo</Badge>,
    ].filter(Boolean);
    return bits.length ? <>{bits}</> : undefined;
  };
  const row = (d: SettingDef) => (
    <SettingRowFor key={d.id} def={d} ctx={ctx} query={query} focused={!results && d.id === setting} tags={tags(d)} />
  );

  return (
    <div className="flex min-h-0 flex-1 max-[720px]:flex-col" data-testid="settings-page">
      <aside className="flex w-60 shrink-0 flex-col gap-3 overflow-y-auto border-r border-line bg-surface-1 px-3 py-4 max-[720px]:max-h-56 max-[720px]:w-auto max-[720px]:border-r-0 max-[720px]:border-b">
        <a className="px-2.5 font-sans text-s text-dim no-underline hover:text-fg" href={href({ name: "project", id: pid })}>
          <span aria-hidden="true">‹ </span>Back to Agents
        </a>
        <h1 className="m-0 px-2.5 font-sans text-[20px] font-semibold text-fg">Settings</h1>
        <SectionNav label="Settings sections" testid="settings-nav" current={results ? null : group} onPick={() => clear()}
          items={GROUPS.map((g) => ({
            id: g.id, label: g.label, icon: g.icon, href: href({ name: "settings", project: pid, group: g.id }),
            count: results ? byGroup(g.id).length : undefined,
            marked: availableSettings.some((d) => d.group === g.id && states[d.id]?.changed),
            markLabel: "Has changed settings",
          }))} />
      </aside>
      <main className="min-w-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-[880px] flex-col gap-5 px-6 pt-5 pb-16">
          <div className="flex flex-col gap-3">
            <SearchBox value={query} onChange={setQuery} label="Search settings" placeholder="Search settings, e.g. merge, notify, model"
              suggestions={suggestions} suggestionsLabel={query.trim() ? "Jump to" : "Often changed"} onPick={pick}
              inputRef={search} testid="settings-search" />
            <div className="flex flex-wrap items-center gap-2" role="group" aria-label="Show">
              {FILTERS.map((f) => (
                <FilterChip key={f.id} label={f.label} count={count(f.id)} selected={filter === f.id}
                  onClick={() => setFilter(f.id)} testid={`settings-filter-${f.id}`} />
              ))}
            </div>
          </div>
          {unavailable && <Unavailable what="Project settings" endpoint={`GET /v1/projects/${pid}/settings`} />}
          {loadErr && <FormError>{loadErr} <Button kind="quiet" onClick={() => void reload()}>Retry</Button></FormError>}
          {results ? (
            shown.length ? GROUPS.filter((g) => byGroup(g.id).length).map((g) => (
              <SettingGroup key={g.id} id={`group-${g.id}`} title={g.label} icon={g.icon} testid={`settings-group-${g.id}`}>
                {byGroup(g.id).map(row)}
              </SettingGroup>
            )) : (
              <div className="flex flex-col items-start gap-2 py-6 font-sans text-control text-dim" data-testid="settings-none">
                <span><Icon name="search" /> No settings match{query.trim() ? <> “{query.trim()}”</> : null}{filter !== "all" ? ` in ${FILTERS.find((f) => f.id === filter)!.label}` : ""}.</span>
                <Button kind="quiet" onClick={clear}>Show all settings</Button>
              </div>
            )
          ) : (
            <SettingGroup id={`group-${group}`} title={groupOf(group).label} question={groupOf(group).question} icon={groupOf(group).icon}
              testid={`settings-group-${group}`}>
              {byGroup(group).map(row)}
            </SettingGroup>
          )}
        </div>
      </main>
    </div>
  );
}
