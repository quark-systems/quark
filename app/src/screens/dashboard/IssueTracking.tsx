// Project dashboard, Settings › Issue tracking: where the Project keeps its issues. Built in (its
// Beads database) or one external tracker; decisions and memory stay in Beads either way. Changing
// it moves the open issues once (preview first), then the Project keeps them in the new place.
import React, { useEffect, useState } from "react";
import { api, IssueHook, IssueMigrationReport, IssueRelabelReport, IssueProviderKind, IssueTracking as Tracking, IssueTrackingStatus, JiraMappedStatus, NotAvailable, Project, ProjectCredentials } from "../../api";
import { KeptToken } from "../../components/KeptToken";
import { githubRepo } from "../../issues";
import { secretsOffText } from "../../secrets";
import { useCapabilities } from "../../store";
import { ago, errText } from "../../util";
import { Button, ControlRow, Disclosure, Field, FieldHint, FormActions, FormError, OptionCards, SecretBox, TextInput } from "../../ui";

const PROVIDERS: { value: IssueProviderKind; label: string; description: string }[] = [
  { value: "builtin", label: "Built in", description: "Issues live in this project's own Beads database, outside its repos." },
  { value: "github", label: "GitHub Issues", description: "One GitHub repository's issues are this project's issues. Agents read and write them there." },
  { value: "jira", label: "Jira", description: "One Jira Cloud project's issues are this project's issues, written as the person whose API token it is." },
  { value: "linear", label: "Linear", description: "One Linear team's issues are this project's issues, written as the person whose API key it is." },
];

const MAPPED: { key: JiraMappedStatus; label: string; jira: string; linear: string }[] = [
  { key: "open", label: "Open", jira: "To Do", linear: "Todo" },
  { key: "in_progress", label: "In progress", jira: "In Progress", linear: "In Progress" },
  { key: "closed", label: "Closed", jira: "Done", linear: "Done" },
];

const host = (site: string) => site.replace(/^https?:\/\//, "").replace(/\/+$/, "");
export const describe = (t: Tracking) =>
  t.provider === "github" ? `GitHub Issues in ${t.github?.repository ?? "?"}`
    : t.provider === "jira" ? `Jira project ${t.jira?.project ?? "?"} on ${host(t.jira?.site ?? "?")}`
    : t.provider === "linear" ? `Linear team ${t.linear?.team ?? "?"}`
    : "Built in (Beads)";
/** Same issues: same tracker and repository or project, whatever else differs. */
const samePlace = (a: Tracking, b: Tracking) => {
  if (a.provider !== b.provider) return false;
  const low = (x?: string | null) => (x ?? "").trim().replace(/\/+$/, "").toLowerCase();
  if (a.provider === "github") return low(a.github?.repository) === low(b.github?.repository);
  if (a.provider === "jira") return low(a.jira?.site) === low(b.jira?.site) && low(a.jira?.project) === low(b.jira?.project);
  if (a.provider === "linear") return low(a.linear?.team) === low(b.linear?.team);
  return true;
};
const mappingOf = (t: Tracking) => (t.provider === "linear" ? t.linear?.statuses : t.jira?.statuses) ?? {};
const statusesOf = (t: Tracking) => JSON.stringify(Object.entries(mappingOf(t)).filter(([, v]) => v?.trim()).sort());

export function IssueTracking({ project }: { project: Project }) {
  const pid = project.id;
  const [status, setStatus] = useState<IssueTrackingStatus | null>(null);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const load = () => api.issueTracking(pid).then(setStatus, (e) => setLoadErr(errText(e)));
  useEffect(() => { setStatus(null); void load(); }, [pid]);
  if (loadErr) return <FormError>{loadErr}</FormError>;
  if (!status) return <p className="faint">Loading…</p>;
  return <Editor key={`${pid}:${describe(status)}`} project={project} status={status} onChanged={setStatus} />;
}

function Editor({ project, status, onChanged }: { project: Project; status: IssueTrackingStatus; onChanged: (s: IssueTrackingStatus) => void }) {
  const pid = project.id;
  const current: Tracking = { provider: status.provider, github: status.github ?? null, jira: status.jira ?? null, linear: status.linear ?? null, decisions: status.decisions ?? "off" };
  const repos = (project.repos ?? []).map((r) => githubRepo(r.url)).filter((r): r is string => !!r);
  const [provider, setProvider] = useState<IssueProviderKind>(current.provider);
  const [repository, setRepository] = useState(current.github?.repository ?? repos[0] ?? "");
  const [site, setSite] = useState(current.jira?.site ?? "");
  const [jiraKey, setJiraKey] = useState(current.jira?.project ?? "");
  const [email, setEmail] = useState(current.jira?.email ?? "");
  const [team, setTeam] = useState(current.linear?.team ?? "");
  const [statuses, setStatuses] = useState<Partial<Record<JiraMappedStatus, string>>>(mappingOf(current));
  const [record, setRecord] = useState(current.decisions === "record");
  const [closeSource, setCloseSource] = useState(true);
  const [preview, setPreview] = useState<IssueMigrationReport | null>(null);
  const [done, setDone] = useState<IssueMigrationReport | null>(null);
  const [busy, setBusy] = useState<"check" | "preview" | "move" | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const kept = Object.fromEntries(Object.entries(statuses).map(([k, v]) => [k, v?.trim()]).filter(([, v]) => v));
  const decisions = record ? "record" as const : "off" as const;
  const wanted: Tracking = provider === "github" ? { provider, github: { repository: repository.trim() }, decisions }
    : provider === "jira" ? { provider, jira: { site: site.trim(), project: jiraKey.trim().toUpperCase(), email: email.trim(), statuses: kept }, decisions }
    : provider === "linear" ? { provider, linear: { team: team.trim().toUpperCase(), statuses: kept }, decisions }
    : { provider };
  const changed = !samePlace(wanted, current);
  // Only other settings for the same tracker (its status mapping): saved, nothing moves.
  const tweaked = !changed && (statusesOf(wanted) !== statusesOf(current) || (wanted.jira?.email ?? "") !== (current.jira?.email ?? "")
    || (wanted.decisions ?? "off") !== (current.decisions ?? "off"));
  // One external tracker to another goes through built in, so nothing is lost on the way.
  const viaBuiltin = changed && current.provider !== "builtin" && wanted.provider !== "builtin";
  const fromExternal = current.provider !== "builtin";
  const complete = provider === "github" ? repository.includes("/")
    : provider === "jira" ? !!site.trim() && !!jiraKey.trim() && email.includes("@")
    : provider === "linear" ? !!team.trim() : true;

  const run = async <T,>(what: NonNullable<typeof busy>, f: () => Promise<T>) => {
    setBusy(what); setErr(null);
    try { return await f(); } catch (e) { setErr(errText(e)); return undefined; } finally { setBusy(null); }
  };
  const check = () => run("check", async () => onChanged(await api.checkIssueTracking(pid)));
  const dryRun = () => run("preview", async () => setPreview(await api.migrateIssueTracking(pid, { to: wanted, dry_run: true, close_source: closeSource })));
  const move = () => run("move", async () => {
    const r = await api.migrateIssueTracking(pid, { to: wanted, close_source: closeSource });
    setDone(r); setPreview(null);
    onChanged(await api.checkIssueTracking(pid));
  });
  const save = () => run("move", async () => { await api.setIssueTracking(pid, wanted); onChanged(await api.checkIssueTracking(pid)); });
  const reset = () => {
    setProvider(current.provider); setRepository(current.github?.repository ?? repos[0] ?? "");
    setSite(current.jira?.site ?? ""); setJiraKey(current.jira?.project ?? ""); setEmail(current.jira?.email ?? ""); setTeam(current.linear?.team ?? ""); setStatuses(mappingOf(current)); setRecord(current.decisions === "record");
    setPreview(null); setErr(null);
  };
  const edit = <T,>(set: (v: T) => void) => (v: T) => { set(v); setPreview(null); };

  return (
    <div className="flex flex-col gap-3" data-testid="issue-tracking">
      <div className="set-row">
        <span data-testid="issue-tracking-current">Issues are kept in: <b>{describe(current)}</b>.</span>
        <Button kind="quiet" onClick={() => void check()} disabled={!!busy} data-testid="issue-tracking-check">{busy === "check" ? "Checking…" : "Check"}</Button>
      </div>
      {status.health && (
        <FieldHint>
          <span className={status.health.ok ? "" : "bad"} data-testid="issue-tracking-health">Checked {ago(status.health.checked_at)}: {status.health.message}</span>
        </FieldHint>
      )}
      {current.provider === "github" && <Relabel pid={pid} />}
      {current.provider !== "builtin" && <Webhook pid={pid} />}
      {done && (
        <FieldHint>
          <span data-testid="issue-tracking-done">{summary(done)}</span>
        </FieldHint>
      )}

      <OptionCards name={`issue-tracker-${pid}`} value={provider} options={PROVIDERS} onChange={(v) => { setProvider(v); setPreview(null); }} />
      {provider === "github" && (
        <Field label="GitHub repository">
          <TextInput mono value={repository} placeholder="owner/repo" list={`issue-repos-${pid}`}
            onChange={(e) => { setRepository(e.target.value); setPreview(null); }} />
          <datalist id={`issue-repos-${pid}`}>{repos.map((r) => <option key={r} value={r} />)}</datalist>
        </Field>
      )}
      {provider === "jira" && (
        <>
          <ControlRow>
            <Field label="Jira site">
              <TextInput mono value={site} placeholder="https://acme.atlassian.net" onChange={(e) => edit(setSite)(e.target.value)} />
            </Field>
            <Field label="Project key">
              <TextInput mono value={jiraKey} placeholder="QRK" onChange={(e) => edit(setJiraKey)(e.target.value)} />
            </Field>
          </ControlRow>
          <Field label="Atlassian account email">
            <TextInput value={email} placeholder="you@company.com" onChange={(e) => edit(setEmail)(e.target.value)} />
          </Field>
          <TrackerToken pid={pid} kind="jira" />
        </>
      )}
      {provider === "linear" && (
        <>
          <Field label="Team key">
            <TextInput mono value={team} placeholder="ENG" onChange={(e) => edit(setTeam)(e.target.value)} />
          </Field>
          <TrackerToken pid={pid} kind="linear" />
        </>
      )}
      {(provider === "jira" || provider === "linear") && (
        <Disclosure summary="Status mapping">
          <FieldHint>
            {provider === "jira"
              ? "Leave empty to use each status's category. Name a status where the workflow has several, such as In Review."
              : "Leave empty to use the team's first state of each type. Name a state where the team has several, such as In Review."}
          </FieldHint>
          <ControlRow>
            {MAPPED.map((m) => (
              <Field key={m.key} label={m.label}>
                <TextInput value={statuses[m.key] ?? ""} placeholder={provider === "jira" ? m.jira : m.linear}
                  onChange={(e) => edit(setStatuses)({ ...statuses, [m.key]: e.target.value })} />
              </Field>
            ))}
          </ControlRow>
        </Disclosure>
      )}
      {provider !== "builtin" && (
        <label className="sync-on">
          <input type="checkbox" checked={record} onChange={(e) => { setRecord(e.target.checked); setPreview(null); }} data-testid="issue-tracking-record-decisions" />{" "}
          Record decisions in the tracker: each open decision gets an issue there, which the issues it blocks wait for, closed with the answer. Answer them in Quark.
        </label>
      )}
      {changed && fromExternal && !viaBuiltin && (
        <label className="sync-on">
          <input type="checkbox" checked={closeSource} onChange={(e) => { setCloseSource(e.target.checked); setPreview(null); }} />{" "}
          Close the issues in {current.github?.repository ?? current.jira?.project ?? current.linear?.team ?? "the tracker"} once they are moved
        </label>
      )}
      <FieldHint>
        Decisions and memory stay in Beads either way. Switching moves the open issues once: each is created in the new place,
        {fromExternal ? " and" : " and its bead is closed with a link to it,"} tasks working on it follow it. You can run it again if it stops part way.
      </FieldHint>
      {viaBuiltin && <FormError>Move the issues to Built in first, then to the other tracker.</FormError>}

      {preview && (
        <div className="flex flex-col gap-1" data-testid="issue-tracking-preview">
          <span>{summary(preview)}</span>
          {preview.moved.length > 0 && (
            <ul className="faint">
              {preview.moved.slice(0, 20).map((m) => (
                <li key={m.from}>{m.title} <span className="mono">({m.from}{m.linked && m.to ? ` → ${m.to}, already there` : ""})</span></li>
              ))}
              {preview.moved.length > 20 && <li>and {preview.moved.length - 20} more</li>}
            </ul>
          )}
        </div>
      )}
      {err && <FormError>{err}</FormError>}
      {tweaked && (
        <FormActions>
          <Button kind="quiet" onClick={reset} disabled={!!busy}>Cancel</Button>
          <Button kind="primary" onClick={() => void save()} disabled={!!busy || !complete} data-testid="issue-tracking-save">{busy ? "Saving…" : "Save"}</Button>
        </FormActions>
      )}
      {changed && !viaBuiltin && (
        <FormActions>
          <Button kind="quiet" onClick={reset} disabled={!!busy}>Cancel</Button>
          {preview
            ? <Button kind="primary" onClick={() => void move()} disabled={!!busy} data-testid="issue-tracking-move">
                {busy === "move" ? "Moving…" : preview.moved.length ? `Move ${preview.moved.length} issue${preview.moved.length === 1 ? "" : "s"} and switch` : "Switch"}
              </Button>
            : <Button kind="primary" onClick={() => void dryRun()} disabled={!!busy || !complete} data-testid="issue-tracking-preview-button">
                {busy === "preview" ? "Checking…" : "Preview"}
              </Button>}
        </FormActions>
      )}
    </div>
  );
}

function summary(r: IssueMigrationReport): string {
  const made = r.moved.filter((m) => !m.linked).length;
  const found = r.moved.length - made;
  const where = r.to === "github" ? "GitHub Issues" : r.to === "jira" ? "Jira" : r.to === "linear" ? "Linear" : "built-in tracking";
  if (!r.moved.length) return r.dry_run ? `No open issues to move; the project switches to ${where}.` : `Switched to ${where}.`;
  const parts = [
    `${made} issue${made === 1 ? "" : "s"} ${r.dry_run ? "to create" : "created"}`,
    found ? `${found} already there` : null,
    r.links ? `${r.links} link${r.links === 1 ? "" : "s"}` : null,
    r.tasks ? `${r.tasks} task${r.tasks === 1 ? "" : "s"} follow${r.tasks === 1 ? "s" : ""}` : null,
  ].filter(Boolean);
  return r.dry_run ? `Moving to ${where}: ${parts.join(", ")}.` : `Moved to ${where}: ${parts.join(", ")}.`;
}

const TOKENS = {
  jira: {
    what: "Jira API token", placeholder: "ATATT…", field: "jira_token" as const,
    set: api.setProjectJiraToken, clear: api.clearProjectJiraToken,
    hint: "Create one at id.atlassian.com under Security › API tokens, signed in as the account above.",
  },
  linear: {
    what: "Linear API key", placeholder: "lin_api_…", field: "linear_token" as const,
    set: api.setProjectLinearToken, clear: api.clearProjectLinearToken,
    hint: "Create a personal API key in Linear's security settings. Quark's writes go as the key's owner.",
  },
};

/** Old-form labels (`type::feature`, `priority::high`, `status:in-progress`) on GitHub issues, made GitHub's own. */
function Relabel({ pid }: { pid: string }) {
  const [report, setReport] = useState<IssueRelabelReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const run = async (dryRun: boolean) => {
    setBusy(true); setErr(null);
    try { setReport(await api.relabelIssueTracking(pid, dryRun)); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const pending = report?.dry_run && (report.issues.length > 0 || report.labels_removed.length > 0);
  return (
    <Disclosure summary="Labels">
      <div className="flex flex-col gap-2" data-testid="issue-tracking-relabel">
        <FieldHint>
          Quark uses GitHub's own labels: bug, enhancement (feature), and single names for the rest: epic, chore, in progress, blocked,
          deferred, P0, P1, P3, P4. A task and P2 have no label. Issues from an earlier sync may carry labels such as type::feature or
          priority::high; fixing replaces them and deletes the old labels from the repository.
        </FieldHint>
        {report && (
          <div className="flex flex-col gap-1" data-testid="issue-tracking-relabel-report">
            <span>
              {report.issues.length === 0 && report.labels_removed.length === 0
                ? "Every label is already in this scheme."
                : `${report.dry_run ? "Would change" : "Changed"} the labels on ${report.issues.length} issue${report.issues.length === 1 ? "" : "s"}${report.labels_removed.length ? ` and ${report.dry_run ? "delete" : "deleted"} ${report.labels_removed.join(", ")}` : ""}.`}
            </span>
            {report.issues.length > 0 && (
              <ul className="faint">
                {report.issues.slice(0, 20).map((i) => (
                  <li key={i.id}>{i.title} <span className="mono">({i.id}: {i.from.join(", ") || "none"} → {i.to.join(", ") || "none"})</span></li>
                ))}
                {report.issues.length > 20 && <li>and {report.issues.length - 20} more</li>}
              </ul>
            )}
          </div>
        )}
        {err && <FormError>{err}</FormError>}
        <div>
          {pending
            ? <Button kind="primary" onClick={() => void run(false)} disabled={busy} data-testid="issue-tracking-relabel-fix">{busy ? "Fixing…" : "Fix labels"}</Button>
            : <Button kind="quiet" onClick={() => void run(true)} disabled={busy} data-testid="issue-tracking-relabel-preview">{busy ? "Checking…" : "Check labels"}</Button>}
        </div>
      </div>
    </Disclosure>
  );
}

/** Quark reads an external tracker every two minutes; on a Quark Cluster a webhook shows changes at once. */
function Webhook({ pid }: { pid: string }) {
  const [hook, setHook] = useState<IssueHook | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const make = async () => {
    setBusy(true); setErr(null);
    try { setHook(await api.makeIssueHook(pid)); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <Disclosure summary="Webhook">
      <div className="flex flex-col gap-2" data-testid="issue-tracking-webhook">
        <FieldHint>Quark reads the tracker every two minutes. On a Quark Cluster, a webhook from the tracker shows changes at once. Making a new secret replaces the old one.</FieldHint>
        {hook && (
          <SecretBox className="flex flex-col gap-1">
            <Field label="Path"><TextInput mono readOnly value={hook.path} data-testid="issue-tracking-webhook-path" /></Field>
            <Field label="Secret (shown once)"><TextInput mono readOnly value={hook.secret} data-testid="issue-tracking-webhook-secret" /></Field>
            <FieldHint><span data-testid="issue-tracking-webhook-how">{hook.how}</span></FieldHint>
          </SecretBox>
        )}
        {err && <FormError>{err}</FormError>}
        <div>
          <Button kind="quiet" onClick={() => void make()} disabled={busy} data-testid="issue-tracking-webhook-make">
            {busy ? "Making…" : hook ? "Make another secret" : "Make webhook secret"}
          </Button>
        </div>
      </div>
    </Disclosure>
  );
}

/** The token Quark signs in to Jira or Linear with. */
function TrackerToken({ pid, kind }: { pid: string; kind: keyof typeof TOKENS }) {
  const t = TOKENS[kind];
  const caps = useCapabilities();
  const [creds, setCreds] = useState<ProjectCredentials | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    api.projectCredentials(pid).then(setCreds).catch((e) => { if (!(e instanceof NotAvailable)) setErr(errText(e)); });
  }, [pid]);
  if (err) return <FormError>{err}</FormError>;
  if (!creds) return null;
  return (
    <div className="flex flex-col gap-1">
      <span className="font-sans text-control font-medium text-dim">{t.what}</span>
      {!caps.keychain ? <FieldHint>This Quark doesn't store tokens. {secretsOffText(caps.secrets_off)}</FieldHint> : <KeptToken kept={creds[t.field]} what={t.what} testId={`issue-tracking-${kind}-token`} placeholder={t.placeholder}
        onSave={async (v) => setCreds(await t.set(pid, v))}
        onForget={async () => setCreds(await t.clear(pid))} />}
      <FieldHint>{t.hint}</FieldHint>
    </div>
  );
}
