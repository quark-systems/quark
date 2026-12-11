// Project dashboard, Settings › Issue tracking: where the Project keeps its issues. Built in (its
// Beads database) or one external tracker; decisions and memory stay in Beads either way. Changing
// it moves the open issues once (preview first), then the Project keeps them in the new place.
import React, { useEffect, useState } from "react";
import { api, IssueMigrationReport, IssueProviderKind, IssueTracking as Tracking, IssueTrackingStatus, JiraMappedStatus, NotAvailable, Project, ProjectCredentials } from "../../api";
import { KeptToken } from "../../components/KeptToken";
import { githubRepo } from "../../issues";
import { ago, errText } from "../../util";
import { Button, ControlRow, Disclosure, Field, FieldHint, FormActions, FormError, OptionCards, TextInput } from "../../ui";

const PROVIDERS: { value: IssueProviderKind; label: string; description: string }[] = [
  { value: "builtin", label: "Built in", description: "Issues live in this project's own Beads database, outside its repos." },
  { value: "github", label: "GitHub Issues", description: "One GitHub repository's issues are this project's issues. Agents read and write them there." },
  { value: "jira", label: "Jira", description: "One Jira Cloud project's issues are this project's issues, written as the person whose API token it is." },
];

const MAPPED: { key: JiraMappedStatus; label: string; hint: string }[] = [
  { key: "open", label: "Open", hint: "To Do" },
  { key: "in_progress", label: "In progress", hint: "In Progress" },
  { key: "closed", label: "Closed", hint: "Done" },
];

const host = (site: string) => site.replace(/^https?:\/\//, "").replace(/\/+$/, "");
export const describe = (t: Tracking) =>
  t.provider === "github" ? `GitHub Issues in ${t.github?.repository ?? "?"}`
    : t.provider === "jira" ? `Jira project ${t.jira?.project ?? "?"} on ${host(t.jira?.site ?? "?")}`
    : "Built in (Beads)";
/** Same issues: same tracker and repository or project, whatever else differs. */
const samePlace = (a: Tracking, b: Tracking) => {
  if (a.provider !== b.provider) return false;
  const low = (x?: string | null) => (x ?? "").trim().replace(/\/+$/, "").toLowerCase();
  if (a.provider === "github") return low(a.github?.repository) === low(b.github?.repository);
  if (a.provider === "jira") return low(a.jira?.site) === low(b.jira?.site) && low(a.jira?.project) === low(b.jira?.project);
  return true;
};
const statusesOf = (t: Tracking) => JSON.stringify(Object.entries(t.jira?.statuses ?? {}).filter(([, v]) => v?.trim()).sort());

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
  const current: Tracking = { provider: status.provider, github: status.github ?? null, jira: status.jira ?? null };
  const repos = (project.repos ?? []).map((r) => githubRepo(r.url)).filter((r): r is string => !!r);
  const [provider, setProvider] = useState<IssueProviderKind>(current.provider);
  const [repository, setRepository] = useState(current.github?.repository ?? repos[0] ?? "");
  const [site, setSite] = useState(current.jira?.site ?? "");
  const [jiraKey, setJiraKey] = useState(current.jira?.project ?? "");
  const [email, setEmail] = useState(current.jira?.email ?? "");
  const [statuses, setStatuses] = useState<Partial<Record<JiraMappedStatus, string>>>(current.jira?.statuses ?? {});
  const [closeSource, setCloseSource] = useState(true);
  const [preview, setPreview] = useState<IssueMigrationReport | null>(null);
  const [done, setDone] = useState<IssueMigrationReport | null>(null);
  const [busy, setBusy] = useState<"check" | "preview" | "move" | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const kept = Object.fromEntries(Object.entries(statuses).map(([k, v]) => [k, v?.trim()]).filter(([, v]) => v));
  const wanted: Tracking = provider === "github" ? { provider, github: { repository: repository.trim() } }
    : provider === "jira" ? { provider, jira: { site: site.trim(), project: jiraKey.trim().toUpperCase(), email: email.trim(), statuses: kept } }
    : { provider };
  const changed = !samePlace(wanted, current);
  // Only other settings for the same tracker (the Jira status mapping): saved, nothing moves.
  const tweaked = !changed && (statusesOf(wanted) !== statusesOf(current) || (wanted.jira?.email ?? "") !== (current.jira?.email ?? ""));
  // One external tracker to another goes through built in, so nothing is lost on the way.
  const viaBuiltin = changed && current.provider !== "builtin" && wanted.provider !== "builtin";
  const fromExternal = current.provider !== "builtin";
  const complete = provider === "github" ? repository.includes("/")
    : provider === "jira" ? !!site.trim() && !!jiraKey.trim() && email.includes("@") : true;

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
    setSite(current.jira?.site ?? ""); setJiraKey(current.jira?.project ?? ""); setEmail(current.jira?.email ?? ""); setStatuses(current.jira?.statuses ?? {});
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
          <JiraToken pid={pid} />
          <Disclosure summary="Status mapping">
            <FieldHint>Leave empty to use each status's category. Name a status where the workflow has several, such as In Review.</FieldHint>
            <ControlRow>
              {MAPPED.map((m) => (
                <Field key={m.key} label={m.label}>
                  <TextInput value={statuses[m.key] ?? ""} placeholder={m.hint}
                    onChange={(e) => edit(setStatuses)({ ...statuses, [m.key]: e.target.value })} />
                </Field>
              ))}
            </ControlRow>
          </Disclosure>
        </>
      )}
      {changed && fromExternal && !viaBuiltin && (
        <label className="sync-on">
          <input type="checkbox" checked={closeSource} onChange={(e) => { setCloseSource(e.target.checked); setPreview(null); }} />{" "}
          Close the issues in {current.github?.repository ?? current.jira?.project ?? "the tracker"} once they are moved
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
  const where = r.to === "github" ? "GitHub Issues" : r.to === "jira" ? "Jira" : "built-in tracking";
  if (!r.moved.length) return r.dry_run ? `No open issues to move; the project switches to ${where}.` : `Switched to ${where}.`;
  const parts = [
    `${made} issue${made === 1 ? "" : "s"} ${r.dry_run ? "to create" : "created"}`,
    found ? `${found} already there` : null,
    r.links ? `${r.links} link${r.links === 1 ? "" : "s"}` : null,
    r.tasks ? `${r.tasks} task${r.tasks === 1 ? "" : "s"} follow${r.tasks === 1 ? "s" : ""}` : null,
  ].filter(Boolean);
  return r.dry_run ? `Moving to ${where}: ${parts.join(", ")}.` : `Moved to ${where}: ${parts.join(", ")}.`;
}

/** The Atlassian API token Quark signs in to Jira with, kept in the Keychain. */
function JiraToken({ pid }: { pid: string }) {
  const [creds, setCreds] = useState<ProjectCredentials | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    api.projectCredentials(pid).then(setCreds).catch((e) => { if (!(e instanceof NotAvailable)) setErr(errText(e)); });
  }, [pid]);
  if (err) return <FormError>{err}</FormError>;
  if (!creds) return null;
  return (
    <div className="flex flex-col gap-1">
      <span className="font-sans text-control font-medium text-dim">Jira API token</span>
      <KeptToken kept={creds.jira_token} what="Jira API token" testId="issue-tracking-jira-token" placeholder="ATATT…"
        onSave={async (t) => setCreds(await api.setProjectJiraToken(pid, t))}
        onForget={async () => setCreds(await api.clearProjectJiraToken(pid))} />
      <FieldHint>Create one at id.atlassian.com under Security › API tokens, signed in as the account above.</FieldHint>
    </div>
  );
}
