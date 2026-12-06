// Project dashboard, Settings tab: every per-Project switch in one place. Repositories, standing approval, merge targets,
// the coordinator's agent and compaction and each source's holdout tests change here; delivery is shown as chosen at creation;
// issue sync rules are edited here; dispatch rules, pools and memory are summarized with a link to the screen that edits them.
import React, { useEffect, useState } from "react";
import { api, ApiError, CompactionSettings, NotAvailable, Project, ProjectCredentials, ProjectSettings, SourceVerification } from "../../api";
import { href } from "../../nav";
import { addProject, useStore } from "../../store";
import { errText } from "../../util";
import { Unavailable } from "../../components/Unavailable";
import { StandingApproval } from "../../components/StandingApproval";
import { MergeTargets } from "../../components/MergeTargets";
import { PersonaPicker } from "../../components/PersonaPicker";
import { IssueSync } from "./IssueSync";
import { ProjectLifecycle } from "../../components/ProjectLifecycle";
import { HideProject } from "../../components/HideProject";
import { ProjectCollections } from "../../components/ProjectCollections";
import { ProjectIconPicker } from "../../components/ProjectIconPicker";
import { ChangeAgent } from "../../components/ChangeAgent";
import { ProjectRepos } from "../../components/ProjectRepos";
import { KeptToken } from "../../components/KeptToken";
import { Button, TextInput } from "../../ui";
import "./settings.css";
import "./overview.css";

const DELIVERY = {
  gated: ["Gated", "Every change passes the verification gates before its pull request opens."],
  direct: ["Direct", "Workers open the pull request directly; CI is the only check."],
} as const;

export function Settings({ project: pid }: { project: string }) {
  const project = useStore((s) => s.projects[pid]);
  const connected = useStore((s) => s.connected);
  const [settings, setSettings] = useState<ProjectSettings | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const load = () => {
    setLoadErr(null);
    return api.projectSettings(pid).then(setSettings)
      .catch((e) => { if (e instanceof NotAvailable) setUnavailable(true); else setLoadErr(errText(e)); });
  };
  useEffect(() => { void load(); }, [pid, connected]);

  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<{ text: string; stale: boolean } | null>(null);
  const setHoldout = async (source: string, enabled: boolean) => {
    if (!settings) return;
    setBusy(source); setErr(null);
    try {
      setSettings(await api.updateProjectSettings(pid, { revision: settings.verification.revision, holdout: [{ source, enabled }] }));
    } catch (e) {
      setErr({ text: errText(e), stale: e instanceof ApiError && e.code === "settings_changed" });
    } finally { setBusy(null); }
  };

  if (!project) {
    return <div className="empty">{connected ? "This project does not exist on the daemon." : "Waiting for the daemon…"}</div>;
  }
  const s = settings;
  const agent = s?.agent_config ?? project.agent_config;
  return (
    <>
      <div className="screen settings">
        {unavailable && <Unavailable what="Project settings" endpoint={`GET /v1/projects/${pid}/settings`} />}
        {loadErr && <div className="set-error" role="alert">{loadErr} <button className="btn" onClick={() => void load()}>Retry</button></div>}
        <div className="set-body">
          <Section title="Name" testId="settings-name-section">
            <Rename project={project} />
          </Section>

          <Section title="Repositories" testId="settings-repos">
            <ProjectRepos project={project} />
            <p className="faint">An added repository or local folder is cloned into the project's workspace and its coordinator is told.
              A removed one is set aside in the workspace, never deleted; the repository itself is never touched.</p>
          </Section>

          <Section title="GitHub token" testId="settings-github-token">
            <GithubToken pid={pid} />
            <p className="faint">Workers of this project on worker hosts clone, push and open PRs with it: a fine-grained token for
              the project's repositories. It is kept in the Keychain and used by no other project. Workers on this Mac use its own
              git and gh sign-in.</p>
          </Section>

          <Section title="Merging" testId="settings-merging">
            <StandingApproval project={project} />
            <p className="faint">When on, the coordinator merges this Project's pull requests as soon as their checks pass.</p>
          </Section>

          <Section title="Merging into other branches" testId="settings-merge-targets">
            <MergeTargets project={project} />
            <p className="faint">Off, a repository's pull requests merge only into its default branch. On, a pull request merges
              into the branch it is based on, such as an integration or release branch: rebased, verified and kept green against
              that branch, and its task is done once it lands there. Stacked pull requests still merge from the bottom up.</p>
          </Section>

          <Section title="Delivery" testId="settings-delivery">
            {s && <>
              <div className="set-row"><span className="pill accent" data-testid="settings-delivery-mode">{DELIVERY[s.delivery][0]}</span>
                <span className="dim">{DELIVERY[s.delivery][1]}</span></div>
              <p className="faint">Chosen when the Project was created.</p>
            </>}
          </Section>

          <Section title="Agent" testId="settings-agent">
            {agent ? (
              <dl className="set-kv">
                <dt>Harness</dt><dd className="mono">{agent.harness}</dd>
                <dt>Model</dt><dd className="mono">{agent.model ?? "harness default"}</dd>
                <dt>Effort</dt><dd className="mono">{agent.effort ?? "harness default"}</dd>
                <dt>Pool</dt><dd className="mono" data-testid="settings-pool">{agent.pool ?? "default account"}</dd>
              </dl>
            ) : <p className="faint">No agent configured.</p>}
            <p className="faint">The coordinator runs with this agent, and workers do too unless dispatch rules pick another. A blank model or effort is the harness's own default.</p>
            <ChangeAgent pid={pid} agent={agent} onChanged={() => void load()} />
            <a className="btn" href={href({ name: "accounts" })}>Accounts and pools</a>
          </Section>

          <Section title="Compaction" testId="settings-compaction">
            {s?.compaction && <Compaction pid={pid} value={s.compaction} onSaved={setSettings} />}
            <p className="faint">Compacting replaces the coordinator's conversation with a summary, so each turn reads less.
              Quark asks it to wrap up first, so what it learned is saved to memory and issues.</p>
          </Section>

          <Section title="Verification gates" testId="settings-gates">
            {s?.verification.error && <div className="set-error" role="alert">{s.verification.error}</div>}
            {s && !s.verification.revision && <p className="faint">This Project has no project.yaml to declare gates in.</p>}
            {s?.verification.sources.map((v) => (
              <Source key={v.source} v={v} busy={busy === v.source} onHoldout={(on) => void setHoldout(v.source, on)} />
            ))}
            {err && <div className="set-error" role="alert" data-testid="settings-error">{err.text}
              {err.stale && <button className="btn" onClick={() => { setErr(null); void load(); }}>Load again</button>}</div>}
            <p className="faint">Checks and journeys are declared per source under <span className="mono">verification</span> in the Project repo's project.yaml.</p>
          </Section>

          <Section title="Dispatch" testId="settings-dispatch">
            {s && (s.dispatch.error
              ? <div className="set-error" role="alert">{s.dispatch.error}</div>
              : <p data-testid="settings-dispatch-summary">
                {s.dispatch.source === "defaults" ? "Follows the app-wide Dispatch rules: " : ""}
                {plural(s.dispatch.rules, "rule")} and {plural(s.dispatch.default_candidates, "default candidate")}.{" "}
                {s.dispatch.classifier && s.dispatch.classifier !== "none" ? `Classifier: ${s.dispatch.classifier}.` : "No classifier; the coordinator picks."}
              </p>)}
            <a className="btn" href={href({ name: "dispatch", project: pid })} data-testid="settings-open-dispatch">Edit dispatch rules</a>
          </Section>

          <Section title="Automation" testId="settings-automation">
            <p className="faint">The coordinator's inbox, trigger rules, and what reaches you while you are away or quiet.</p>
            <a className="btn" href={href({ name: "automation", project: pid })} data-testid="settings-open-automation">Open automation</a>
          </Section>

          <Section title="Issue sync" testId="settings-issue-sync">
            <IssueSync project={project} />
          </Section>

          <Section title="Memory" testId="settings-memory">
            {s && <p data-testid="settings-memory-summary">
              {plural(s.memory.entries, "entry", "entries")}, {plural(s.memory.proposals_to_review, "proposal")} to review.
            </p>}
            <a className="btn" href={href({ name: "memory", project: pid })} data-testid="settings-open-memory">Open memory</a>
          </Section>

          <Section title="Persona" testId="settings-persona">
            <PersonaPicker projectId={pid} />
            <p className="faint">Role names, how agents address you and some labels. It changes how the Project reads, not what it does.</p>
          </Section>

          <Section title="Icon" testId="settings-icon">
            <ProjectIconPicker project={project} />
            <p className="faint">The glyph the left list shows this project with. Without one it uses the default.</p>
          </Section>

          <Section title="Collections" testId="settings-collections">
            <ProjectCollections project={project} />
            <p className="faint">Collections group the left list. A project can be in several, or none; turn the grouping
              off in the app menu to see every project flat.</p>
          </Section>

          <Section title="Visibility" testId="settings-visibility">
            <HideProject project={project} />
            <p className="faint">A hidden project is left out of the left list, All projects, decisions, the PR center and the palette until
              you turn on Show hidden projects in the app menu. Its coordinator and workers keep running.</p>
          </Section>

          <Section title="Archive or delete" testId="settings-lifecycle">
            <ProjectLifecycle project={project} />
          </Section>
        </div>
      </div>
    </>
  );
}

function GithubToken({ pid }: { pid: string }) {
  const connected = useStore((s) => s.connected);
  const [creds, setCreds] = useState<ProjectCredentials | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    api.projectCredentials(pid).then(setCreds)
      .catch((e) => { if (!(e instanceof NotAvailable)) setErr(errText(e)); });
  }, [pid, connected]);
  if (err) return <div className="set-error" role="alert">{err}</div>;
  if (!creds) return null;
  return (
    <KeptToken kept={creds.github_token} what="GitHub token" testId="settings-github-token" placeholder="github_pat_…"
      onSave={async (t) => setCreds(await api.setProjectGithubToken(pid, t))}
      onForget={async () => setCreds(await api.clearProjectGithubToken(pid))} />
  );
}

/** The coordinator's automatic compaction: on or off, and the context size that sets it off. */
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
    <>
      <div className="set-row">
        <TextInput value={name} disabled={busy} invalid={trimmed === ""} style={{ minWidth: 240 }}
          aria-label="Project name" data-testid="settings-name"
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter" && changed) void save(); }} />
        {changed && <Button disabled={busy} onClick={() => void save()} data-testid="settings-name-save">Save</Button>}
      </div>
      {trimmed === "" && <div className="set-error" role="alert">A project needs a name.</div>}
      {err && <div className="set-error" role="alert">{err}</div>}
      <p className="faint">Only what you read changes. The workspace folder, issues, pull requests and the coordinator's
        window are keyed by the project's id, so nothing moves.</p>
    </>
  );
}

function Compaction({ pid, value, onSaved }: { pid: string; value: CompactionSettings; onSaved: (s: ProjectSettings) => void }) {
  const [pct, setPct] = useState(String(value.at_percent));
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => { setPct(String(value.at_percent)); }, [value.at_percent]);
  const save = async (next: CompactionSettings) => {
    setBusy(true); setErr(null);
    try { onSaved(await api.updateProjectSettings(pid, { compaction: next })); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const at = Number(pct);
  const valid = pct !== "" && Number.isInteger(at) && at >= 10 && at <= 95;
  return (
    <>
      <label className={"standing" + (value.auto ? " on" : "")} data-testid="settings-compaction-auto">
        <input type="checkbox" checked={value.auto} disabled={busy} onChange={() => void save({ ...value, auto: !value.auto })}
          aria-label="Compact the coordinator automatically" />
        <span className="switch" aria-hidden />
        <span>{value.auto ? "Compact automatically" : "Off: the harness compacts on its own when the context is nearly full"}</span>
      </label>
      <div className="set-row">
        <span>Compact when the context window is</span>
        <TextInput mono value={pct} inputMode="numeric" style={{ width: 64 }} disabled={busy} invalid={!valid}
          aria-label="Compaction threshold in percent of the context window" data-testid="settings-compaction-at"
          onChange={(e) => setPct(e.target.value.trim())}
          onKeyDown={(e) => { if (e.key === "Enter" && valid && at !== value.at_percent) void save({ ...value, at_percent: at }); }} />
        <span>% full</span>
        {valid && at !== value.at_percent && <Button disabled={busy} onClick={() => void save({ ...value, at_percent: at })} data-testid="settings-compaction-save">Save</Button>}
      </div>
      {!valid && <div className="set-error" role="alert">Use a whole number from 10 to 95.</div>}
      {err && <div className="set-error" role="alert">{err}</div>}
    </>
  );
}

function Section({ title, testId, children }: { title: string; testId: string; children: React.ReactNode }) {
  return (
    <section className="set-section" data-testid={testId}>
      <h2>{title}</h2>
      {children}
    </section>
  );
}

function Source({ v, busy, onHoldout }: { v: SourceVerification; busy: boolean; onHoldout: (on: boolean) => void }) {
  const h = v.holdout;
  const runs = h.enabled && h.categories.length > 0;
  return (
    <div className="set-source" data-testid="settings-source">
      <div className="set-source-name mono">{v.source}</div>
      <div className="set-gate">
        <span className="set-gate-kind">Checks</span>
        {v.checks.length ? (
          <ul>{v.checks.map((c) => <li key={c.name}><span className="mono">{c.name}</span> <span className="faint mono">{c.run}</span></li>)}</ul>
        ) : <span className="faint">none</span>}
      </div>
      <div className="set-gate">
        <span className="set-gate-kind">Journeys</span>
        {v.journeys ? <span className="mono faint">{v.journeys.start} → {v.journeys.url}</span> : <span className="faint">none</span>}
      </div>
      <div className="set-gate">
        <span className="set-gate-kind">Holdout</span>
        <label className={"standing" + (h.enabled ? " on" : "")} data-testid="settings-holdout">
          <input type="checkbox" checked={h.enabled} disabled={busy} onChange={() => onHoldout(!h.enabled)}
            aria-label={`Holdout tests for ${v.source}`} />
          <span className="switch" aria-hidden />
          <span data-testid="settings-holdout-state">{
            runs ? `Runs ${plural(h.categories.length, "category", "categories")}: ${h.categories.join(", ")}`
              : h.enabled ? "On, but there are no tests under holdout/" + v.source
                : "Off" + (h.categories.length ? ` (${plural(h.categories.length, "category", "categories")} not run)` : "")
          }</span>
        </label>
      </div>
    </div>
  );
}

function plural(n: number, one: string, many = one + "s") { return `${n} ${n === 1 ? one : many}`; }
