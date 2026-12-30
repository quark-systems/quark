// One SettingRow per setting in the registry, by id. Each row says what the setting does, shows its
// control, and keeps its own save. The page decides which rows show (group, search, filter) and
// passes the tags (Changed, Needs attention, Commits to project repo).
import React, { useEffect, useState } from "react";
import {
  AgentConfig, api, ApiError, CompactionSettings, HarnessInfo, NotAvailable, Project, ProjectAutomation, ProjectCloudAccount, ProjectSettings, ReviewLoopSettings, ReviewSettings, SourceVerification, VerifySettings,
} from "../../api";
import { href } from "../../nav";
import { addProject, useStore } from "../../store";
import { errText } from "../../util";
import { ChangeAgent } from "../../components/ChangeAgent";
import { HideProject } from "../../components/HideProject";
import { MergeTargets } from "../../components/MergeTargets";
import { PersonaPicker } from "../../components/PersonaPicker";
import { ProjectCloudAccountPicker } from "../../components/ProjectCloudAccount";
import { ProjectCollections } from "../../components/ProjectCollections";
import { ProjectIconPicker } from "../../components/ProjectIconPicker";
import { ProgramOffice } from "../../components/ProgramOffice";
import { ProjectLifecycle } from "../../components/ProjectLifecycle";
import { ProjectMoveSection } from "../../components/ProjectMove";
import { ProjectSplitControl } from "../../components/ProjectSplit";
import { ProjectTransferControl } from "../../components/ProjectTransfer";
import { ProjectRepos } from "../../components/ProjectRepos";
import { ProjectSecrets } from "../../components/ProjectSecrets";
import { IssueTracking } from "../dashboard/IssueTracking";
import { Dispatch } from "../Dispatch";
import { AwayPolicy, TriggerRules } from "./automation";
import { SettingDef } from "./registry";
import { AgentStarts, Attribution, Badge, Button, ButtonLink, Field, FieldHint, FormError, Select, SettingRow, TextInput, Toggle } from "../../ui";

/** What every row can read and change. */
export interface SettingsCtx {
  pid: string;
  project: Project;
  settings: ProjectSettings | null;
  setSettings: (s: ProjectSettings) => void;
  reload: () => Promise<void>;
  automation: ProjectAutomation | null;
  setAutomation: (a: ProjectAutomation) => void;
  reloadAutomation: () => Promise<void>;
  /** The project's cloud account and the ones its owner may use; null where there is nothing to pick. */
  cloud: ProjectCloudAccount | null;
  setCloud: (c: ProjectCloudAccount) => void;
  /** Shown inside its group rather than as a search result: wide editors open in full. */
  inGroup: boolean;
  /** The Project was first learned of through an event, so its attribution is being asked for. */
  attributionAsking?: boolean;
}

export interface RowProps {
  def: SettingDef;
  ctx: SettingsCtx;
  query: string;
  focused: boolean;
  tags?: React.ReactNode;
}

type Parts = { control?: React.ReactNode; children?: React.ReactNode; help?: React.ReactNode };

/** Change agent and the coordinator's starts together: a completed
 *  change or restart bumps the counter, which becomes the starts'
 *  watchKey, so the list re-reads (bounded) for the new start. */
function CoordinatorAgent({ pid, agent, onChanged }: { pid: string; agent?: AgentConfig | null; onChanged: () => void }) {
  const [starts, setStarts] = useState(0);
  const bump = () => setStarts((n) => n + 1);
  return (
    <>
      <ChangeAgent pid={pid} agent={agent} onChanged={() => { onChanged(); bump(); }} />
      <AgentStarts projectId={pid} coordinatorOnly title="Coordinator starts" watchKey={String(starts)} />
    </>
  );
}

const DELIVERY = {
  gated: ["Gated", "Every change passes the verification gates before its pull request opens."],
  direct: ["Direct", "Workers open the pull request directly; CI is the only check."],
} as const;

export function SettingRowFor(p: RowProps) {
  const parts = PARTS[p.def.id]?.(p) ?? {};
  return (
    <SettingRow id={`setting-${p.def.id}`} title={p.def.title} help={parts.help ?? p.def.help} query={p.query}
      focused={p.focused} tags={p.tags} control={parts.control} testid={`setting-${p.def.id}`}>
      {parts.children}
    </SettingRow>
  );
}

const Loading = () => <span className="font-sans text-s text-dim">Loading…</span>;

const PARTS: Record<string, (p: RowProps) => Parts> = {
  name: ({ ctx }) => ({ control: <Rename project={ctx.project} /> }),
  started: ({ ctx }) => ({ children: ctx.attributionAsking ? <Loading /> : <Attribution subject="project" startedBy={ctx.project.started_by} accountable={ctx.project.accountable} /> }),
  icon: ({ ctx }) => ({ children: <ProjectIconPicker project={ctx.project} /> }),
  persona: ({ ctx }) => ({ control: <PersonaPicker projectId={ctx.pid} /> }),
  collections: ({ ctx }) => ({ children: <ProjectCollections project={ctx.project} /> }),
  "program-office": ({ ctx }) => ({ control: <ProgramOffice project={ctx.project} /> }),

  repositories: ({ ctx }) => ({ children: <ProjectRepos project={ctx.project} /> }),
  "issue-tracking": ({ ctx }) => ({ children: <IssueTracking project={ctx.project} /> }),
  secrets: ({ ctx }) => ({ children: <ProjectSecrets pid={ctx.pid} projectName={ctx.project.name} /> }),
  "cloud-account": ({ ctx }) => (ctx.cloud ? { control: <ProjectCloudAccountPicker pid={ctx.pid} cloud={ctx.cloud} onChange={ctx.setCloud} /> } : {}),
  "web-search": () => ({
    control: <ButtonLink kind="quiet" href={href({ name: "defaults", tab: "websearch" })} data-testid="setting-web-search-open">Open Web search</ButtonLink>,
    children: <p className="m-0 font-sans text-s text-dim">This is one setting for all Projects, not for this one. Change it in the app-wide Dispatch, under Web search.</p>,
  }),

  agent: ({ ctx }) => {
    const agent = ctx.settings?.agent_config ?? ctx.project.agent_config;
    return {
      control: <ButtonLink kind="quiet" href={href({ name: "accounts" })}>Accounts and pools</ButtonLink>,
      children: <>
        {agent ? (
          <dl className="m-0 grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 font-sans text-control">
            <dt className="text-dim">Harness</dt><dd className="m-0 font-mono text-fg">{agent.harness}</dd>
            <dt className="text-dim">Model</dt><dd className="m-0 font-mono text-fg">{agent.model ?? "harness default"}</dd>
            <dt className="text-dim">Effort</dt><dd className="m-0 font-mono text-fg">{agent.effort ?? "harness default"}</dd>
            <dt className="text-dim">Pool</dt><dd className="m-0 font-mono text-fg" data-testid="settings-pool">{agent.pool ?? "default account"}</dd>
          </dl>
        ) : <span className="font-sans text-s text-dim">No agent configured.</span>}
        <CoordinatorAgent pid={ctx.pid} agent={agent} onChanged={() => void ctx.reload()} />
      </>,
    };
  },
  compaction: ({ ctx }) => ctx.settings?.compaction ? compaction(ctx, ctx.settings.compaction) : { control: <Loading /> },

  "dispatch-rules": ({ ctx }) => {
    const d = ctx.settings?.dispatch;
    const summary = d && (d.error
      ? <FormError>{d.error}</FormError>
      : <span data-testid="settings-dispatch-summary">
        {d.source === "defaults" ? "Follows the app-wide rules: " : ""}
        {plural(d.rules, "rule")} and {plural(d.default_candidates, "default candidate")}.{" "}
        {d.classifier && d.classifier !== "none" ? `Classifier: ${d.classifier}.` : "No classifier; the coordinator picks."}
      </span>);
    if (!ctx.inGroup) {
      return {
        help: summary ?? undefined,
        control: <ButtonLink href={href({ name: "settings", project: ctx.pid, group: "dispatch" })} data-testid="settings-open-dispatch">Open dispatch rules</ButtonLink>,
      };
    }
    return { help: summary ?? undefined, children: <Dispatch project={ctx.pid} /> };
  },

  delivery: ({ ctx }) => {
    const s = ctx.settings;
    if (!s) return { control: <Loading /> };
    return { help: DELIVERY[s.delivery][1] + " Chosen when the project was created.", control: <Badge tone="action" testid="settings-delivery-mode">{DELIVERY[s.delivery][0]}</Badge> };
  },
  gates: ({ ctx }) => ({ children: <Gates ctx={ctx} /> }),
  holdout: ({ ctx }) => ({ children: <Holdout ctx={ctx} /> }),
  "review-loop": ({ ctx }) => ({ children: <ReviewLoop ctx={ctx} /> }),
  "merge-when-green": ({ ctx }) => ({ control: <MergeWhenGreen project={ctx.project} /> }),
  "merge-cooldown": ({ ctx }) => ({ children: <MergeCooldown ctx={ctx} /> }),
  "recheck-before-merge": ({ ctx }) => ({ children: <RecheckBeforeMerge ctx={ctx} /> }),
  "merge-targets": ({ ctx }) => ({ children: <MergeTargets project={ctx.project} /> }),

  away: ({ ctx }) => ({
    children: ctx.automation
      ? <AwayPolicy pid={ctx.pid} a={ctx.automation} onSaved={(away) => ctx.setAutomation({ ...ctx.automation!, away })} />
      : <Loading />,
  }),
  "trigger-rules": ({ ctx }) => ({
    children: ctx.automation ? <TriggerRules pid={ctx.pid} rules={ctx.automation.rules} reload={ctx.reloadAutomation} /> : <Loading />,
  }),

  hide: ({ ctx }) => ({ control: <HideProject project={ctx.project} /> }),
  "where-it-runs": ({ ctx }) => ({ children: <ProjectMoveSection project={ctx.project} /> }),
  split: ({ ctx }) => ({ control: <ProjectSplitControl project={ctx.project} /> }),
  transfer: ({ ctx }) => ({ control: <ProjectTransferControl project={ctx.project} /> }),
  merge: ({ ctx }) => ({ control: <ProjectTransferControl project={ctx.project} merge /> }),
  archive: ({ ctx }) => ({ children: <ProjectLifecycle project={ctx.project} /> }),
};

function Rename({ project }: { project: Project }) {
  const [name, setName] = useState(project.name);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => { setName(project.name); }, [project.name]);
  const trimmed = name.trim();
  const changed = trimmed !== "" && trimmed !== project.name;
  const save = async () => {
    setBusy(true); setErr(null);
    try {
      const p = await api.renameProject(project.id, trimmed);
      addProject(p && typeof p === "object" ? { ...project, ...p } : { ...project, name: trimmed });
    } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <div className="flex flex-col items-end gap-1.5">
      <div className="flex items-center gap-2">
        <TextInput value={name} disabled={busy} invalid={trimmed === ""} className="w-60"
          aria-label="Project name" data-testid="settings-name"
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter" && changed) void save(); }} />
        {changed && <Button kind="primary" disabled={busy} onClick={() => void save()} data-testid="settings-name-save">Save</Button>}
      </div>
      {trimmed === "" && <FormError>A project needs a name.</FormError>}
      {err && <FormError>{err}</FormError>}
    </div>
  );
}

function compaction(ctx: SettingsCtx, value: CompactionSettings): Parts {
  return {
    control: <CompactionAuto ctx={ctx} value={value} />,
    children: <CompactionAt ctx={ctx} value={value} />,
  };
}

function useSave(ctx: SettingsCtx) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const save = async (next: CompactionSettings) => {
    setBusy(true); setErr(null);
    try { ctx.setSettings(await api.updateProjectSettings(ctx.pid, { compaction: next })); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return { busy, err, save };
}

function CompactionAuto({ ctx, value }: { ctx: SettingsCtx; value: CompactionSettings }) {
  const { busy, err, save } = useSave(ctx);
  return (
    <span className="flex items-center gap-2" data-testid="settings-compaction-auto" data-on={value.auto || undefined}>
      {err && <span className="font-sans text-s text-red" role="alert">{err}</span>}
      <Toggle checked={value.auto} disabled={busy} onCheckedChange={(auto) => void save({ ...value, auto })}
        label="Compact the coordinator automatically" />
    </span>
  );
}

function CompactionAt({ ctx, value }: { ctx: SettingsCtx; value: CompactionSettings }) {
  const { busy, err, save } = useSave(ctx);
  const [pct, setPct] = useState(String(value.at_percent));
  useEffect(() => { setPct(String(value.at_percent)); }, [value.at_percent]);
  const at = Number(pct);
  const valid = pct !== "" && Number.isInteger(at) && at >= 10 && at <= 95;
  if (!value.auto) return <FieldHint>Off: the harness compacts on its own when the context is nearly full.</FieldHint>;
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 font-sans text-control text-fg">
        <span>Compact when the context window is</span>
        <TextInput mono value={pct} inputMode="numeric" className="w-16" disabled={busy} invalid={!valid}
          aria-label="Compaction threshold in percent of the context window" data-testid="settings-compaction-at"
          onChange={(e) => setPct(e.target.value.trim())}
          onKeyDown={(e) => { if (e.key === "Enter" && valid && at !== value.at_percent) void save({ ...value, at_percent: at }); }} />
        <span>% full</span>
        {valid && at !== value.at_percent && <Button kind="primary" disabled={busy} onClick={() => void save({ ...value, at_percent: at })} data-testid="settings-compaction-save">Save</Button>}
      </div>
      {!valid && <FormError>Use a whole number from 10 to 95.</FormError>}
      {err && <FormError>{err}</FormError>}
    </>
  );
}

function MergeWhenGreen({ project }: { project: Project }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const on = !!project.standing_approval;
  const set = async (next: boolean) => {
    setBusy(true); setErr(null);
    try {
      const p = await api.setStandingApproval(project.id, next);
      addProject(p && typeof p === "object" ? { ...project, ...p } : { ...project, standing_approval: next });
    } catch (e) {
      setErr(e instanceof NotAvailable ? "Not available from this daemon yet" : errText(e));
    } finally { setBusy(false); }
  };
  return (
    <span className="flex items-center gap-2" data-testid="merge-when-green" data-on={on || undefined}>
      {err && <span className="font-sans text-s text-red" role="alert">{err}</span>}
      <Toggle checked={on} disabled={busy} onCheckedChange={(next) => void set(next)} label="Merge pull requests when checks pass"
        testid="merge-when-green-toggle" />
    </span>
  );
}

function MergeCooldown({ ctx }: { ctx: SettingsCtx }) {
  const s = ctx.settings;
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const minutes = s?.merge_cooldown_minutes ?? ctx.project.merge_cooldown_minutes ?? 0;
  const reviewer = s?.merge_cooldown_reviewer ?? ctx.project.merge_cooldown_reviewer ?? null;
  const [mins, setMins] = useState(String(minutes));
  const [who, setWho] = useState(reviewer ?? "");
  useEffect(() => { setMins(String(minutes)); }, [minutes]);
  useEffect(() => { setWho(reviewer ?? ""); }, [reviewer]);
  if (!s) return <Loading />;
  const parsed = Number(mins);
  const valid = mins !== "" && Number.isInteger(parsed) && parsed >= 0 && parsed <= 120;
  const changed = valid && (parsed !== minutes || who.trim() !== (reviewer ?? ""));
  const save = async () => {
    setBusy(true); setErr(null);
    try {
      ctx.setSettings(await api.updateProjectSettings(ctx.pid, {
        merge_cooldown_minutes: parsed,
        merge_cooldown_reviewer: who.trim(),
      }));
    } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <div className="flex flex-col gap-2" data-testid="merge-cooldown">
      {err && <FormError>{err}</FormError>}
      <div className="flex flex-wrap items-center gap-2 font-sans text-control text-fg">
        <span>Wait</span>
        <TextInput mono value={mins} inputMode="numeric" className="w-16" disabled={busy} invalid={!valid}
          aria-label="Cooldown in minutes before automatic merging" data-testid="merge-cooldown-minutes"
          onChange={(e) => setMins(e.target.value.trim())}
          onKeyDown={(e) => { if (e.key === "Enter" && changed) void save(); }} />
        <span>minutes after a pull request leaves draft before merging by itself (0 turns it off)</span>
      </div>
      <div className="flex flex-wrap items-center gap-2 font-sans text-control text-fg">
        <span>Reviewer whose answer ends the wait early (for example, chatgpt-codex-connector), or leave blank</span>
        <TextInput value={who} disabled={busy} className="w-64"
          aria-label="Reviewer who ends the cooldown early" data-testid="merge-cooldown-reviewer"
          onChange={(e) => setWho(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter" && changed) void save(); }} />
      </div>
      {changed && <span><Button kind="primary" disabled={busy} onClick={() => void save()} data-testid="merge-cooldown-save">Save</Button></span>}
      {!valid && <FormError>Use a whole number from 0 to 120.</FormError>}
    </div>
  );
}

const RECHECK_CHOICES = [
  { value: "always" as const, label: "Always", help: "Bring the pull request up to date with main and run its checks again before merging. Safest, and the most check rounds." },
  { value: "same_files" as const, label: "Only when main changed the same files", help: "Merge on the checks the pull request already passed when main changed no file it changes. Files left out, such as CHANGELOG.md, do not count when they merge cleanly. Fewer check rounds; a file in common still gets checked again." },
];

function RecheckBeforeMerge({ ctx }: { ctx: SettingsCtx }) {
  const s = ctx.settings;
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [exempt, setExempt] = useState("");
  const mode = s?.merge_recheck ?? ctx.project.merge_recheck ?? "always";
  const exemptList = s?.merge_recheck_exempt ?? ctx.project.merge_recheck_exempt ?? ["CHANGELOG.md"];
  useEffect(() => { setExempt(exemptList.join(", ")); }, [exemptList.join(", ")]);
  if (!s) return <Loading />;
  const save = async (change: { merge_recheck?: typeof mode; merge_recheck_exempt?: string[] }) => {
    setBusy(true); setErr(null);
    try { ctx.setSettings(await api.updateProjectSettings(ctx.pid, change)); }
    catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const parsed = exempt.split(",").map((f) => f.trim()).filter(Boolean);
  const exemptChanged = parsed.join() !== exemptList.join();
  return (
    <div className="flex flex-col gap-2" data-testid="recheck-before-merge">
      {err && <FormError>{err}</FormError>}
      <Field label="Re-check before a merge" hint={RECHECK_CHOICES.find((c) => c.value === mode)?.help}>
        <Select value={mode} onValueChange={(v) => void save({ merge_recheck: v as typeof mode })} disabled={busy} aria-label="Re-check before a merge" testid="recheck-before-merge-select">
          {RECHECK_CHOICES.map((c) => <option key={c.value} value={c.value}>{c.label}</option>)}
        </Select>
      </Field>
      {mode === "same_files" && (
        <div className="flex flex-wrap items-center gap-2">
          <TextInput value={exempt} onChange={(e) => setExempt(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && exemptChanged) void save({ merge_recheck_exempt: parsed }); }}
            aria-label="Files left out of the comparison" data-testid="recheck-before-merge-exempt" className="w-72" placeholder="CHANGELOG.md" />
          <span className="font-sans text-s text-dim">Files left out of the comparison, separated by commas. They do not count as the same file when they merge cleanly.</span>
          {exemptChanged && <Button disabled={busy} onClick={() => void save({ merge_recheck_exempt: parsed })} data-testid="recheck-before-merge-exempt-save">Save</Button>}
        </div>
      )}
    </div>
  );
}

/** Each source's checks and journeys, read from project.yaml. The coordinator keeps them; a change is asked of it. */
function Gates({ ctx }: { ctx: SettingsCtx }) {
  const s = ctx.settings;
  const [ask, setAsk] = useState("");
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  if (!s) return <Loading />;
  const send = async () => {
    setBusy(true); setErr(null); setSent(false);
    try { await api.postInboxNote(ctx.pid, `Verification gates: ${ask.trim()}`); setAsk(""); setSent(true); }
    catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <>
      {s.verification.error && <FormError>{s.verification.error}</FormError>}
      {!s.verification.revision && <FieldHint>This project has no project.yaml to declare gates in.</FieldHint>}
      {s.verification.sources.map((v) => <GateSource key={v.source} v={v} />)}
      <div className="flex flex-wrap items-center gap-2">
        <TextInput className="min-w-0 flex-[1_1_280px]" value={ask} placeholder="Run the e2e journeys on every pull request"
          aria-label="What to change in the verification gates" data-testid="gates-ask"
          onChange={(e) => { setAsk(e.target.value); setSent(false); }}
          onKeyDown={(e) => { if (e.key === "Enter" && ask.trim()) void send(); }} />
        <Button disabled={busy || !ask.trim()} onClick={() => void send()} data-testid="gates-ask-send">Ask the coordinator</Button>
      </div>
      {sent && <FieldHint><span data-testid="gates-ask-sent">Left in the coordinator's inbox. It changes the gates and tells you.</span></FieldHint>}
      {err && <FormError>{err}</FormError>}
    </>
  );
}

function GateSource({ v }: { v: SourceVerification }) {
  return (
    <div className="flex flex-col gap-1.5 rounded-m border border-line bg-surface-2 px-3 py-2" data-testid="settings-source">
      <span className="font-mono text-control text-fg">{v.source}</span>
      <div className="grid grid-cols-[80px_1fr] gap-x-3 gap-y-1 font-sans text-s">
        <span className="text-dim">Checks</span>
        {v.checks.length ? (
          <ul className="m-0 flex list-none flex-col gap-0.5 p-0">{v.checks.map((c) => (
            <li key={c.name}><span className="font-mono text-fg">{c.name}</span> <span className="font-mono text-dim">{c.run}</span></li>
          ))}</ul>
        ) : <span className="text-dim">none</span>}
        <span className="text-dim">Journeys</span>
        {v.journeys ? <span className="font-mono text-dim">{v.journeys.start} → {v.journeys.url}</span> : <span className="text-dim">none</span>}
        {!!v.drivers?.length && <>
          <span className="text-dim">Drivers</span>
          <ul className="m-0 flex list-none flex-col gap-0.5 p-0">{v.drivers.map((d) => (
            <li key={d.skill} className="break-words"><span className="font-mono text-fg">{d.surface ?? d.skill}</span>{d.surface && <span className="font-mono text-dim"> {d.skill}</span>}</li>
          ))}</ul>
        </>}
      </div>
    </div>
  );
}

const LOOP_SWITCHES: { key: "enabled" | "post_to_pr" | "draft"; label: string; help: string }[] = [
  { key: "enabled", label: "Run a round on each push", help: "Starts once the worker hands its pull request in. Merging without asking waits for a passed round." },
  { key: "post_to_pr", label: "Post the report on the pull request", help: "A comment for each round, the review with its findings, and the quark/verify and quark/review statuses on its commit." },
  { key: "draft", label: "Keep the pull request a draft until a round passes", help: "Quark marks it ready then." },
];

function ReviewLoop({ ctx }: { ctx: SettingsCtx }) {
  const s = ctx.settings;
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<{ text: string; stale: boolean } | null>(null);
  if (!s) return <Loading />;
  const loop = s.verification.review_loop;
  if (!loop) return <FieldHint>This Quark is too old for the review loop. Update it to turn this on.</FieldHint>;
  if (!s.verification.revision) return <FieldHint>This project has no project.yaml to keep this in.</FieldHint>;
  const set = async (change: Partial<ReviewLoopSettings>) => {
    setBusy(true); setErr(null);
    try {
      ctx.setSettings(await api.updateProjectSettings(ctx.pid, { revision: s.verification.revision, review_loop: { ...loop, ...change } }));
    } catch (e) {
      setErr({ text: errText(e), stale: e instanceof ApiError && e.code === "settings_changed" });
    } finally { setBusy(false); }
  };
  const own = s.verification.sources.filter((v) => v.review_loop);
  return (
    <>
      {LOOP_SWITCHES.filter((w) => w.key === "enabled" || loop.enabled).map((w) => (
        <StepToggle key={w.key} id={w.key} label={w.label} help={w.help} on={loop[w.key]} busy={busy} onChange={(on) => void set({ [w.key]: on })} />
      ))}
      {loop.enabled && loop.max_rounds != null && <MaxRounds value={loop.max_rounds} busy={busy} onChange={(max_rounds) => void set({ max_rounds })} />}
      {loop.enabled && loop.review && <Reviewer review={loop.review} busy={busy} onChange={(review) => void set({ review })} />}
      {loop.enabled && loop.verify && <Verifier verify={loop.verify} busy={busy} onChange={(verify) => void set({ verify })} />}
      {own.map((v) => (
        <FieldHint key={v.source}><span className="font-mono">{v.source}</span> sets its own in project.yaml: {v.review_loop!.enabled ? "on" : "off"}.</FieldHint>
      ))}
      {err && <FormError testid="settings-error">{err.text}
        {err.stale && <> <Button kind="quiet" onClick={() => { setErr(null); void ctx.reload(); }}>Load again</Button></>}</FormError>}
    </>
  );
}

const ROUND_CHOICES = [1, 2, 3, 5, 10];

function MaxRounds({ value, busy, onChange }: { value: number; busy: boolean; onChange: (n: number) => void }) {
  const choices = ROUND_CHOICES.includes(value) ? ROUND_CHOICES : [...ROUND_CHOICES, value].sort((a, b) => a - b);
  return (
    <Field group label="Ask me after" hint="Until then each failed round goes back to the worker. You then choose between more rounds and accepting the change as it is.">
      <Select value={String(value)} onValueChange={(v) => onChange(Number(v))} disabled={busy} aria-label="Ask me after">
        {choices.map((n) => <option key={n} value={String(n)}>{n === 1 ? "Every failed round" : `${n} failed rounds in a row`}</option>)}
      </Select>
    </Field>
  );
}

/** Values of the agent choice that name no agent. */
const OTHER = ":other", ANY = ":any";

/** One of the harnesses that can do the work, or `none`: the choices that leave it to Quark. */
function AgentChoice({ label, hint, agent, none, value, busy, onChange }: {
  label: string; hint: React.ReactNode; agent?: AgentConfig | null; none: { value: string; label: string }[]; value: string;
  busy: boolean; onChange: (agent: AgentConfig | null, value: string) => void;
}) {
  const [harnesses, setHarnesses] = useState<HarnessInfo[]>([]);
  useEffect(() => { api.harnesses().then(setHarnesses).catch(() => setHarnesses([])); }, []);
  const chosen = agent?.harness;
  const workers = harnesses.filter((h) => h.id === chosen || (h.roles.includes("worker") && h.install.installed));
  return (
    <Field group label={label} hint={hint}>
      <Select value={chosen ?? value} onValueChange={(v) => onChange(none.some((n) => n.value === v) ? null : { harness: v }, v)} disabled={busy} aria-label={label}>
        {none.map((n) => <option key={n.value} value={n.value}>{n.label}</option>)}
        {chosen && !workers.some((h) => h.id === chosen) && <option value={chosen}>{chosen}</option>}
        {workers.map((h) => <option key={h.id} value={h.id}>{h.name}{h.id === chosen && agent?.model ? ` (${agent.model})` : ""}</option>)}
      </Select>
    </Field>
  );
}

function StepToggle({ id, label, help, on, busy, onChange }: { id: string; label: string; help: string; on: boolean; busy: boolean; onChange: (on: boolean) => void }) {
  return (
    <div className="flex items-start gap-2.5 font-sans text-control" data-testid={`review-loop-${id}`}>
      <Toggle checked={on} disabled={busy} label={label} onCheckedChange={onChange} />
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-fg">{label}</span>
        <span className="text-s text-dim">{help}</span>
      </div>
    </div>
  );
}

function Reviewer({ review, busy, onChange }: { review: ReviewSettings; busy: boolean; onChange: (r: ReviewSettings) => void }) {
  return (
    <>
      <StepToggle id="review" label="Have another agent review the change" help="Once its checks pass. A blocking finding fails the round. Every review uses tokens."
        on={review.enabled} busy={busy} onChange={(enabled) => onChange({ ...review, enabled })} />
      {review.enabled && (
        <AgentChoice label="Reviewer" agent={review.reviewer} value={review.cross_model ? OTHER : ANY} busy={busy}
          none={[{ value: OTHER, label: "A different agent than the author" }, { value: ANY, label: "Any of the project's agents" }]}
          hint={review.rules
            ? <>Follows <span className="font-mono">{review.rules}</span> in the project repo.</>
            : <>Give it rules of your own with <span className="font-mono">verification.loop.review.rules</span> in project.yaml.</>}
          onChange={(reviewer, v) => onChange({ ...review, reviewer, cross_model: reviewer ? review.cross_model : v === OTHER })} />
      )}
    </>
  );
}

function Verifier({ verify, busy, onChange }: { verify: VerifySettings; busy: boolean; onChange: (v: VerifySettings) => void }) {
  return (
    <>
      <StepToggle id="verify" label="Have an agent use the app" help="Once the review passes. It launches the app and tries what the change touches. A feature that does not work fails the round."
        on={verify.enabled} busy={busy} onChange={(enabled) => onChange({ ...verify, enabled })} />
      {verify.enabled && (
        <AgentChoice label="Verifier" agent={verify.verifier} value={ANY} none={[{ value: ANY, label: "Any of the project's agents" }]} busy={busy}
          hint={<>It needs a verification driver: a skill named <span className="font-mono">verify-…</span> under <span className="font-mono">.agents/skills</span> in the repo that says how to launch and use the app. A repo without one skips this step.</>}
          onChange={(verifier) => onChange({ ...verify, verifier })} />
      )}
    </>
  );
}

function Holdout({ ctx }: { ctx: SettingsCtx }) {
  const s = ctx.settings;
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<{ text: string; stale: boolean } | null>(null);
  if (!s) return <Loading />;
  const set = async (source: string, enabled: boolean) => {
    setBusy(source); setErr(null);
    try {
      ctx.setSettings(await api.updateProjectSettings(ctx.pid, { revision: s.verification.revision, holdout: [{ source, enabled }] }));
    } catch (e) {
      setErr({ text: errText(e), stale: e instanceof ApiError && e.code === "settings_changed" });
    } finally { setBusy(null); }
  };
  if (!s.verification.sources.length) return <FieldHint>No sources declare verification in project.yaml.</FieldHint>;
  return (
    <>
      {s.verification.sources.map((v) => {
        const h = v.holdout;
        const runs = h.enabled && h.categories.length > 0;
        return (
          <div key={v.source} className="flex items-center gap-2.5 font-sans text-control" data-testid="settings-holdout-source">
            <span data-testid="settings-holdout" data-on={h.enabled || undefined}>
              <Toggle checked={h.enabled} disabled={busy !== null} onCheckedChange={(on) => void set(v.source, on)}
                label={`Holdout tests for ${v.source}`} />
            </span>
            <span className="font-mono text-fg">{v.source}</span>
            <span className="text-dim" data-testid="settings-holdout-state">{
              runs ? `Runs ${plural(h.categories.length, "category", "categories")}: ${h.categories.join(", ")}`
                : h.enabled ? "On, but there are no tests under holdout/" + v.source
                  : "Off" + (h.categories.length ? ` (${plural(h.categories.length, "category", "categories")} not run)` : "")
            }</span>
          </div>
        );
      })}
      {err && <FormError testid="settings-error">{err.text}
        {err.stale && <> <Button kind="quiet" onClick={() => { setErr(null); void ctx.reload(); }}>Load again</Button></>}</FormError>}
    </>
  );
}

export function plural(n: number, one: string, many = one + "s") { return `${n} ${n === 1 ? one : many}`; }
