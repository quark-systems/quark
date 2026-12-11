// Project dashboard, Settings › Issue tracking: where the Project keeps its issues. Built in (its
// Beads database) or one external tracker; decisions and memory stay in Beads either way. Changing
// it moves the open issues once (preview first), then the Project keeps them in the new place.
import React, { useEffect, useState } from "react";
import { api, IssueMigrationReport, IssueProviderKind, IssueTracking as Tracking, IssueTrackingStatus, Project } from "../../api";
import { githubRepo } from "../../issues";
import { ago, errText } from "../../util";
import { Button, Field, FieldHint, FormActions, FormError, OptionCards, TextInput } from "../../ui";

const PROVIDERS: { value: IssueProviderKind; label: string; description: string }[] = [
  { value: "builtin", label: "Built in", description: "Issues live in this project's own Beads database, outside its repos." },
  { value: "github", label: "GitHub Issues", description: "One GitHub repository's issues are this project's issues. Agents read and write them there." },
];

const describe = (t: Tracking) => (t.provider === "github" ? `GitHub Issues in ${t.github?.repository ?? "?"}` : "Built in (Beads)");
const same = (a: Tracking, b: Tracking) =>
  a.provider === b.provider && (a.provider !== "github" || (a.github?.repository ?? "").trim().toLowerCase() === (b.github?.repository ?? "").trim().toLowerCase());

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
  const current: Tracking = { provider: status.provider, github: status.github ?? null };
  const repos = (project.repos ?? []).map((r) => githubRepo(r.url)).filter((r): r is string => !!r);
  const [provider, setProvider] = useState<IssueProviderKind>(current.provider);
  const [repository, setRepository] = useState(current.github?.repository ?? repos[0] ?? "");
  const [closeSource, setCloseSource] = useState(true);
  const [preview, setPreview] = useState<IssueMigrationReport | null>(null);
  const [done, setDone] = useState<IssueMigrationReport | null>(null);
  const [busy, setBusy] = useState<"check" | "preview" | "move" | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const wanted: Tracking = provider === "github" ? { provider, github: { repository: repository.trim() } } : { provider };
  const changed = !same(wanted, current);
  // GitHub to another GitHub repository goes through built in, so nothing is lost on the way.
  const viaBuiltin = changed && current.provider !== "builtin" && wanted.provider !== "builtin";
  const fromExternal = current.provider !== "builtin";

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
  const reset = () => { setProvider(current.provider); setRepository(current.github?.repository ?? repos[0] ?? ""); setPreview(null); setErr(null); };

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
      {changed && fromExternal && !viaBuiltin && (
        <label className="sync-on">
          <input type="checkbox" checked={closeSource} onChange={(e) => { setCloseSource(e.target.checked); setPreview(null); }} />{" "}
          Close the issues in {current.github?.repository ?? "the tracker"} once they are moved
        </label>
      )}
      <FieldHint>
        Decisions and memory stay in Beads either way. Switching moves the open issues once: each is created in the new place,
        {fromExternal ? " and" : " and its bead is closed with a link to it,"} tasks working on it follow it. You can run it again if it stops part way.
      </FieldHint>
      {viaBuiltin && <FormError>Move the issues to Built in first, then to the other repository.</FormError>}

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
      {changed && !viaBuiltin && (
        <FormActions>
          <Button kind="quiet" onClick={reset} disabled={!!busy}>Cancel</Button>
          {preview
            ? <Button kind="primary" onClick={() => void move()} disabled={!!busy} data-testid="issue-tracking-move">
                {busy === "move" ? "Moving…" : preview.moved.length ? `Move ${preview.moved.length} issue${preview.moved.length === 1 ? "" : "s"} and switch` : "Switch"}
              </Button>
            : <Button kind="primary" onClick={() => void dryRun()} disabled={!!busy || (provider === "github" && !repository.includes("/"))} data-testid="issue-tracking-preview-button">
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
  const where = r.to === "github" ? "GitHub Issues" : "built-in tracking";
  if (!r.moved.length) return r.dry_run ? `No open issues to move; the project switches to ${where}.` : `Switched to ${where}.`;
  const parts = [
    `${made} issue${made === 1 ? "" : "s"} ${r.dry_run ? "to create" : "created"}`,
    found ? `${found} already there` : null,
    r.links ? `${r.links} link${r.links === 1 ? "" : "s"}` : null,
    r.tasks ? `${r.tasks} task${r.tasks === 1 ? "" : "s"} follow${r.tasks === 1 ? "s" : ""}` : null,
  ].filter(Boolean);
  return r.dry_run ? `Moving to ${where}: ${parts.join(", ")}.` : `Moved to ${where}: ${parts.join(", ")}.`;
}
