// The welcome in a new project's empty coordinator conversation: whether this Mac and the
// project are ready, what the coordinator has to work with (repositories, folder, issues), and
// first messages to send. It goes away once the conversation has its first turn.
import { useEffect, useState } from "react";
import { api, type Issue, type Project, type SetupReport } from "../api";
import { go, href } from "../nav";
import { useLabels } from "../persona";
import { addProject, setIssueSeed, loadAccounts, loadBeads, useStore } from "../store";
import { cloud, cloudControl, consoleUrl, onCluster } from "../cloud";
import { Button, ButtonLink, CoordinatorMark, Kbd, ProjectLabel, cx } from "../ui";
import { MOD, SHIFT } from "../shell/askContext";
import { Icon } from "./transcript/Icon";
import { errText } from "../util";

type StepState = "done" | "todo" | "waiting";

/** What a failed setup means, in plain words, when we know: on a Cluster, GitHub is out of reach (even a public
 *  repository) until the org links its GitHub App, which the egress gateway answers with "egress denied". */
export function setupHint(detail: string | null | undefined, cluster: boolean): string | null {
  if (cluster && detail && /egress denied/.test(detail)) {
    return "Your org hasn't linked GitHub yet, so the Cluster can't reach any repository, public ones included. An admin links it once in Quark Cloud's console (Tools, Source control); then press Retry.";
  }
  return null;
}

/** First messages offered on the welcome; each fills the message box for you to edit and send. */
export function suggestions(project: Pick<Project, "goal" | "repos" | "workspace_path">, openIssues: number): { label: string; text: string }[] {
  const out = [{
    label: "Get your bearings",
    text: "Look over this project's repositories and folders and tell me where things stand: what is there, what state it is in, and what you suggest we work on first.",
  }];
  const goal = project.goal?.trim();
  if (goal) out.push({
    label: "Plan the goal",
    text: `Propose a plan for this project's goal: ${goal}\nBreak it into issues I can review before any workers start.`,
  });
  if (openIssues > 0) out.push({
    label: "Pick a first issue",
    text: "Go through the open issues and tell me which one to start with, and why.",
  });
  return out;
}

/** A repository's short name: its own name, or the last part of its URL. */
export function repoName(r: { url: string; name?: string | null }): string {
  return r.name || r.url.replace(/\.git$/, "").split(/[/:]/).filter(Boolean).pop() || r.url;
}

/** Sets a failed project up again. The repositories that cloned are kept, and a clone that
 *  failed left nothing behind, so this is safe to press as often as it takes. */
function RetrySetup({ project }: { project: Project }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const retry = async () => {
    setBusy(true); setErr(null);
    try {
      addProject(await api.provision(project.id));
    } catch (e) {
      setErr(errText(e)); setBusy(false);
    }
  };
  return (
    <div className="flex flex-col items-end gap-1">
      <Button kind="secondary" disabled={busy} onClick={() => void retry()} data-testid="welcome-retry-setup">
        {busy ? "Retrying…" : "Retry"}
      </Button>
      {err && <span className="text-xs text-danger-fg" role="alert">{err}</span>}
    </div>
  );
}

function Step({ state, title, children, action, testid }: {
  state: StepState; title: string; children?: React.ReactNode; action?: React.ReactNode; testid: string;
}) {
  return (
    <li className="flex items-start gap-3 py-3 border-t border-line first:border-t-0" data-testid={testid} data-state={state}>
      <span className={cx("mt-0.5 flex size-5 shrink-0 items-center justify-center rounded-full border",
        state === "done" ? "border-green text-green" : state === "waiting" ? "border-yellow text-yellow" : "border-line-2 text-faint")}
        aria-label={state === "done" ? "Done" : state === "waiting" ? "Needs attention" : "To do"} role="img">
        {state === "done" ? <Icon kind="check" /> : state === "waiting" ? <Icon kind="warning" /> : null}
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="text-m font-semibold text-fg">{title}</div>
        {children && <div className="text-s text-dim">{children}</div>}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </li>
  );
}

export function Welcome({ project, onSuggest }: { project: Project; onSuggest: (text: string) => void }) {
  const pid = project.id;
  const l = useLabels(pid);
  const coordinator = l.role("coordinator");
  const beads = useStore((s) => s.beads[pid]);
  const [setup, setSetup] = useState<SetupReport | null>(null);
  const [issues, setIssues] = useState<Issue[] | null>(null);
  const cluster = onCluster();
  const [me, setMe] = useState<string | null>(null);
  const accounts = useStore((s) => s.accounts);
  const harness = project.agent_config?.harness ?? null;
  // On a Cluster someone sees only their own sign-ins and the Cluster's shared ones; the coordinator
  // can start once one of them for its agent is signed in.
  const agentReady = Object.values(accounts).some((a) => a.harness === harness && a.enabled !== false && a.health.state === "configured");

  useEffect(() => {
    if (!cluster) return;
    let live = true;
    cloud.me().then((r) => { if (live) setMe(r.user.name || r.user.login || null); }).catch(() => {});
    loadAccounts().catch(() => {});
    return () => { live = false; };
  }, [cluster]);

  useEffect(() => {
    if (cluster) return;
    let live = true;
    api.setup().then((r) => { if (live) setSetup(r); }).catch(() => { /* an older daemon has no Setup */ });
    loadBeads(pid).catch(() => {});
    return () => { live = false; };
  }, [pid]);
  const beadsReady = beads?.state === "ready";
  useEffect(() => {
    if (!beadsReady) return;
    let live = true;
    api.issues(pid, "all").then((list) => { if (live) setIssues(list); }).catch(() => {});
    return () => { live = false; };
  }, [pid, beadsReady]);

  const repos = project.repos ?? [];
  const missing = setup ? setup.checks.filter((c) => c.status !== "ok") : [];
  const open = (issues ?? []).filter((i) => i.status !== "closed");
  const newIssue = () => { setIssueSeed({ project_id: pid, text: "" }); go({ name: "issues", project: pid }); };
  const goal = project.goal?.trim();
  const settingUp = project.status === "provisioning" || project.status === "failed";
  const control = cloudControl();

  return (
    <section className="mx-auto my-6 flex w-full max-w-[640px] flex-col gap-4 rounded-l border border-line-2 bg-surface-1 p-5"
      data-testid="welcome" aria-label={`Welcome to ${project.name}`}>
      <header className="flex items-center gap-3">
        <CoordinatorMark size={32} />
        <div className="flex min-w-0 flex-col">
          <h2 className="m-0 flex min-w-0 items-center gap-2 text-[18px] font-semibold text-fg">
            {cluster && settingUp ? "Getting" : "Welcome to"} <ProjectLabel project={project.id} size="lg" />{cluster && settingUp ? " ready" : ""}
          </h2>
          {cluster && settingUp ? <div className="text-s text-dim">You can close this tab: setting up keeps going on your Quark Cluster.</div>
            : goal && <div className="text-s text-dim">{goal}</div>}
        </div>
      </header>
      <p className="m-0 text-control text-dim">
        This is your conversation with the {coordinator}. It plans the work, starts workers on it, opens PRs and asks you when
        something needs a decision. Here is what it has to work with, and a few ways to start.
      </p>

      <ol className="m-0 list-none p-0">
        {cluster && (
          <Step testid="welcome-signed-in" title={me ? `Signed in as ${me}` : "Signed in"} state="done">
            On your team's Quark Cluster, which keeps working after you close this tab.
          </Step>
        )}
        {!cluster && <Step testid="welcome-setup" title="Set up this Mac"
          state={!setup ? "todo" : missing.length ? (setup.ready ? "done" : "waiting") : "done"}
          action={setup && missing.length > 0 ? <ButtonLink kind="secondary" href={href({ name: "setup" })}>Open Setup</ButtonLink> : undefined}>
          {!setup ? "Checking tools and sign-ins…"
            : !missing.length ? "Tools and sign-ins are in place."
            : `${missing.length} ${missing.length === 1 ? "thing" : "things"} to look at: ${missing.map((c) => c.title).join(", ")}.`}
        </Step>}

        <Step testid="welcome-sources" title="Repositories and folder"
          state={project.status === "failed" ? "waiting" : project.status === "provisioning" ? "todo" : repos.length || project.workspace_path ? "done" : "todo"}
          action={project.status === "failed"
            ? <div className="flex items-start gap-2">
                {cluster && control && <ButtonLink kind="secondary" href={`${consoleUrl(control)}tools`} target="_blank" rel="noreferrer">GitHub access</ButtonLink>}
                <RetrySetup project={project} />
              </div>
            : <ButtonLink kind="quiet" href={href({ name: "settings", project: pid })}>Settings</ButtonLink>}>
          {project.status === "provisioning" ? <div>Cloning repositories…</div>
            : project.status === "failed" ? <>
              {setupHint(project.status_detail, cluster) && <div className="text-fg" data-testid="welcome-setup-hint">{setupHint(project.status_detail, cluster)}</div>}
              <div>Setting up this project failed{project.status_detail ? `: ${project.status_detail}` : ""}.</div>
              <div className="mt-1">Whatever cloned is kept, so Retry only fetches what is still missing. If a repository
                is behind a VPN, connect first.</div>
            </> : null}
          {repos.length > 0 ? (
            <ul className="m-0 mt-1 flex list-none flex-col gap-0.5 p-0" aria-label="Repositories">
              {repos.map((r) => (
                <li key={r.url} className="flex min-w-0 items-baseline gap-2">
                  <span className="font-semibold text-fg">{repoName(r)}</span>
                  <span className="truncate font-mono text-xs text-faint" title={r.url}>{r.url}</span>
                </li>
              ))}
            </ul>
          ) : <div>No repositories yet. The {coordinator} works in the project folder.</div>}
          {project.workspace_path && (
            <div className="mt-1">Folder <span className="font-mono text-xs text-fg">{project.workspace_path}</span></div>
          )}
        </Step>

        {cluster && harness && (
          <Step testid="welcome-agent" title="Connect an agent" state={agentReady ? "done" : "waiting"}
            action={agentReady ? undefined : <Button kind="primary" onClick={() => go({ name: "accounts" })}>Connect an agent</Button>}>
            {agentReady ? "The coordinator signs in with your own account."
              : "The coordinator starts once you've signed in to an agent with your own account."}
          </Step>
        )}

        <Step testid="welcome-issues" title={open.length ? "Pick an issue to work on" : "Create a first issue"}
          state={!beads || beads.state === "setting_up" ? "todo" : !beadsReady ? "waiting" : open.length ? "done" : "todo"}
          action={!beadsReady
            ? <ButtonLink kind="secondary" href={href({ name: "issues", project: pid })}>{beads?.state === "setting_up" ? "Issues" : "Set up issues"}</ButtonLink>
            : open.length
              ? <ButtonLink kind="secondary" href={href({ name: "issues", project: pid })}>Open Issues</ButtonLink>
              : <Button kind="primary" onClick={newIssue}>New issue</Button>}>
          {!beads ? "Checking issues…"
            : beads.state === "setting_up" ? "Issues are being set up."
            : !beadsReady ? `Issues are not set up yet${beads.detail ? `: ${beads.detail}` : "."}`
            : issues === null ? "Loading issues…"
            : open.length ? `${open.length} open ${open.length === 1 ? "issue" : "issues"}. The ${coordinator} starts workers on ready ones.`
            : `Describe a piece of work and the ${coordinator} drafts it as an issue for you to accept.`}
        </Step>
      </ol>

      <div className="flex flex-col gap-2">
        <div className="text-s font-semibold text-dim">Or ask the {coordinator}</div>
        <div className="flex flex-wrap gap-2" data-testid="welcome-suggestions">
          {suggestions(project, open.length).map((s) => (
            <Button key={s.label} kind="secondary" title={s.text} onClick={() => onSuggest(s.text)}>{s.label}</Button>
          ))}
        </div>
      </div>

      <footer className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-line pt-3 text-s text-faint">
        <span className="inline-flex items-center gap-1.5"><Kbd keys={`${MOD}J`} /> next thing that needs you</span>
        <span className="inline-flex items-center gap-1.5"><Kbd keys={`${MOD}P`} /> go anywhere</span>
        <span className="inline-flex items-center gap-1.5"><Kbd keys={`${SHIFT}K`} /> ask on the side</span>
        <span className="inline-flex items-center gap-1.5"><Kbd keys="/" /> commands like /status</span>
      </footer>
    </section>
  );
}
