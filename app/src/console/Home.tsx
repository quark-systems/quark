// Console: Home. It answers "what needs me, and where do I go next?" for the person's role.
// Until setup is done it is the setup list (an admin's: GitHub, agents, their own agent; a
// member's: an agent, then a first project). After that: what needs an admin, the person's own
// projects and agents, and for admins the org's month in three figures.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { AgentRow, Banner, Button, ButtonLink, EmptyState, QuarkLoader, SetupList, StatePill, StatTile, useToast, type SetupStep } from "../ui";
import { AGENTS } from "../agentCatalog";
import { api, ownerId, type OrgSetupState, type AgentPolicy, type CloudCluster, type CloudOrg, type CloudUser, type Fleet, type MyAgent, type OrgGitHub, type OrgInvitation, type OrgMember, type OrgProject, type Usage } from "./api";
import { adminNeeds, adminSteps, memberSteps, setupDone, type HomeStep } from "./homeSteps";
import { clusterRow, hours, when } from "./model";
import type { Page } from "./route";
import { mine, quarkHref, useOpenQuark } from "./runtime";
import { AGENT_CONSENTS, policyFor, PROJECT_AGENTS } from "./Tools";

type LinkProps = { href: string; onClick: (e: React.MouseEvent) => void };

/** The harness a person's stored agent connection is for. */
const KIND_HARNESS: Record<string, string> = { claude: "claude-code", kiro: "kiro", bob: "bob" };
const VENDOR: Record<string, string> = { "claude-code": "Anthropic", kiro: "AWS", bob: "IBM", codex: "OpenAI" };

/** How people connect an agent, in words: "their own Claude subscription". */
function way(harness: string, p: AgentPolicy): string {
  const a = AGENTS.find((x) => x.harness === harness);
  const ways = [a?.onCluster?.subscription && p.subscription && a.subscription, a?.onCluster?.api_key && p.api_key && a.apiKey].filter(Boolean) as string[];
  return ways.length ? ways.join(" or ") : "account";
}

interface Data {
  projects: OrgProject[]; runtimes: CloudCluster[]; policies: AgentPolicy[]; myAgents: MyAgent[];
  github: OrgGitHub | null; setup: OrgSetupState | null; admins: string[]; members: OrgMember[]; invitations: OrgInvitation[]; fleet: Fleet | null; usage: Usage | null;
}

export function Home({ org, user, link, runtimeHref }: { org: CloudOrg; user: CloudUser; link: (page: Page) => LinkProps; runtimeHref: (id: string) => string }) {
  const admin = org.role === "admin";
  const [data, setData] = useState<Data | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  // Whether the agents step is still being answered. It opens when nothing was chosen before this
  // visit and closes on Continue, so flipping one switch doesn't end the step by itself.
  const [choosing, setChoosing] = useState<boolean | null>(null);
  const toast = useToast();
  const quark = useOpenQuark(org, user);

  const load = useCallback(async () => {
    try {
      const quiet = <T,>(p: Promise<T>, d: T) => p.catch(() => d);
      const [projects, runtimes, policies, mineAgents, github, members, invitations, fleet, usage, setup, summary] = await Promise.all([
        api.projects(org.id), api.clusters(org.id), quiet(api.agentPolicies(org.id), []), quiet(api.myAgents().then((r) => r.agents), []),
        admin ? quiet(api.github(org.id), null) : null, quiet(api.members(org.id), []),
        admin ? quiet(api.invitations(org.id), []) : [], admin ? quiet(api.fleet(org.id), null) : null, admin ? quiet(api.usage(org.id), null) : null,
        // A Quark Cloud from before the redesign has neither of these; Home then works them out from the rest.
        admin ? quiet<OrgSetupState | null>(api.setup(org.id), null) : null, quiet(api.summary(org.id).then((r) => r.admins.map((u) => u.name)), null),
      ]);
      const admins = summary ?? members.filter((m) => m.role === "admin").map((m) => m.user.name);
      setData({ projects, runtimes, policies, myAgents: mineAgents, github, setup, admins, members, invitations, fleet, usage });
      setChoosing((was) => was ?? !(setup ? setup.agents_chosen : policies.length > 0));
      setErr(null);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  }, [org.id, admin]);
  useEffect(() => {
    void load();
    const t = setInterval(() => void load(), 30_000);
    return () => clearInterval(t);
  }, [load]);

  const view = useMemo(() => {
    if (!data) return null;
    const allowed = PROJECT_AGENTS.filter((a) => policyFor(data.policies, a.harness).allowed);
    const connected = new Set(data.myAgents.map((a) => KIND_HARNESS[a.kind] ?? a.kind));
    const myProjects = data.projects.filter((p) => ownerId(p) === user.id);
    const rows = data.runtimes.map((c) => clusterRow(c, data.fleet?.clusters[c.id], data.members));
    const steps = admin
      ? adminSteps(org.name, !!org.owner, {
          github: data.github?.installation?.account ?? (data.setup?.github_connected ? "Your org" : null), agentsChosen: choosing === false, agentsOn: allowed.length,
          myAgent: allowed.some((a) => connected.has(a.harness)), invited: data.setup?.invited ?? (data.members.length > 1 || data.invitations.length > 0), inviteSkipped: data.setup?.invite_skipped })
      : memberSteps(org.name, { myAgent: allowed.some((a) => connected.has(a.harness)), projects: myProjects.length });
    return { allowed, connected, myProjects, rows, steps, done: setupDone(steps) };
  }, [data, admin, org.name, org.owner, user.id, choosing]);

  if (err && !data) return <Banner tone="danger" title="Home didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>;
  if (!data || !view) return <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading Home" /></div>;

  const setAllowed = async (harness: string, name: string, on: boolean) => {
    const before = policyFor(data.policies, harness);
    setBusy(harness);
    try {
      await api.setAgentPolicy(org.id, { ...before, allowed: on });
      await load();
      toast(`${name} is ${on ? "on" : "off"} for ${org.name}`, { undo: () => { void api.setAgentPolicy(org.id, before).then(load); } });
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setBusy(null); }
  };

  /** The org's project agents as rows with a switch, inside the "Allow agents" step. */
  const agentSwitches = (
    <div className="mt-3 flex flex-col gap-3">
      <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line">
        {PROJECT_AGENTS.map((a) => {
          const p = policyFor(data.policies, a.harness);
          const on = data.policies.length > 0 ? p.allowed : true;
          const license = AGENT_CONSENTS.some((c) => c.harness === a.harness);
          return <AgentRow key={a.harness} mode="admin" harness={a.harness} name={a.name} on={on} busy={busy === a.harness}
            status={`${VENDOR[a.harness] ?? a.name} · people connect their own ${way(a.harness, p)}${license ? " · its license is accepted on Agents" : ""}`}
            onToggle={(next) => void setAllowed(a.harness, a.name, next)} />;
        })}
      </div>
      <div className="flex flex-wrap items-center gap-3">
        <Button kind="primary" disabled={view.allowed.length === 0 || busy !== null} data-testid="setup-agents-continue"
          onClick={() => {
            // Saving one policy records the choice for the org; the others keep their default.
            const first = view.allowed[0];
            const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
            // Quark Cloud records the choice; one from before the redesign takes a saved policy as the record.
            void api.markSetup(org.id, "agents_chosen")
              .catch(() => (data.policies.length === 0 && first ? api.setAgentPolicy(org.id, policyFor(data.policies, first.harness)) : null))
              .then(load).catch(fail);
            setChoosing(false);
          }}>
          {view.allowed.length === 0 ? "Turn on at least one agent" : `Continue with ${view.allowed.length} ${view.allowed.length === 1 ? "agent" : "agents"}`}
        </Button>
        <span className="text-s text-dim">You can change this any time on Agents.</span>
      </div>
    </div>
  );

  /** The person's own agents among those the org allows. */
  const myAgentRows = (
    <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid="home-my-agents">
      {view.allowed.map((a) => {
        const saved = data.myAgents.find((m) => (KIND_HARNESS[m.kind] ?? m.kind) === a.harness);
        const p = policyFor(data.policies, a.harness);
        return <AgentRow key={a.harness} mode="person" harness={a.harness} name={a.name} state={saved ? "connected" : "none"}
          status={saved ? `Connected with your ${way(a.harness, p)}${saved.since ? ` · since ${new Date(saved.since).toLocaleDateString(undefined, { month: "short", day: "numeric" })}` : ""}` : `Use your own ${way(a.harness, p)}`}
          onConnect={() => link("account").onClick({ preventDefault() {}, button: 0 } as React.MouseEvent)}
          onDisconnect={() => link("account").onClick({ preventDefault() {}, button: 0 } as React.MouseEvent)} />;
      })}
      {view.allowed.length === 0 && <EmptyState title="No agents are allowed yet">{admin ? "Turn one on under Agents." : `An admin of ${org.name} chooses which agents are allowed.`}</EmptyState>}
    </div>
  );

  const stepAction = (s: HomeStep): { action?: React.ReactNode; detail?: React.ReactNode; href?: string } => {
    if (s.id === "github") {
      if (s.state === "done") return { href: link("settings").href };
      if (s.state === "current") return { action: data.github?.install_url
        ? <ButtonLink kind="primary" href={data.github.install_url} data-testid="setup-github">Connect GitHub</ButtonLink>
        : <ButtonLink kind="primary" {...link("settings")}>Connect GitHub</ButtonLink> };
    }
    if (s.id === "agents") {
      if (s.state === "done") return { href: link("agents").href };
      if (s.state === "current") return { detail: <>{s.detail}{agentSwitches}</> };
    }
    if (s.id === "connect") {
      if (s.state === "done") return { href: link("account").href };
      if (s.state === "current") return { detail: <>{s.detail}<div className="mt-3">{myAgentRows}</div></> };
    }
    if (s.id === "invite") {
      if (s.state === "done") return { href: link("people").href };
      return { action: <>
        <ButtonLink kind="secondary" {...link("people")}>Invite people</ButtonLink>
        {data.setup && <Button kind="quiet" data-testid="setup-invite-skip" onClick={() => void api.markSetup(org.id, "invite_skipped").then(load).catch((e) => setErr(e instanceof Error ? e.message : String(e)))}>Skip</Button>}
      </> };
    }
    if (s.id === "project" && s.state === "current") {
      return { action: <Button kind="primary" disabled={quark.starting} onClick={() => void quark.open("#/new")} data-testid="setup-project">{quark.starting ? "Starting Quark…" : "Start a project"}</Button> };
    }
    return {};
  };
  const steps: SetupStep[] = view.steps.map((s) => ({ ...s, ...stepAction(s) }));
  const needs = admin ? adminNeeds(view.rows, data.invitations) : [];
  const admins = data.admins;
  const month = data.usage ? Object.values(data.usage.clusters).reduce((n, c) => n + c.awake_hours, 0) : null;
  const myRuntime = mine(data.runtimes, user.id);
  const first = user.name.split(/\s+/)[0];

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="home">
      <header className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="flex min-w-0 flex-1 flex-col">
          <h1 className="m-0 text-[20px] leading-[1.3] font-semibold wrap-anywhere">
            {view.done ? "Home" : admin ? `Set up ${org.name}` : `Welcome to ${org.name}, ${first}`}
          </h1>
          <p className="m-0 text-dim">
            {view.done ? (admin ? `What needs you in ${org.name}, and your own work.` : `Your projects and agents in ${org.name}.`)
              : admin ? "Projects can run once you have connected an agent of your own." : "Two things to do before your first project."}
          </p>
        </div>
        {view.done && <Button kind="primary" disabled={quark.starting} onClick={() => void quark.open()} data-testid="home-open-quark">{quark.starting ? "Starting Quark…" : "Open Quark"}</Button>}
      </header>
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      {quark.error && <Banner tone="danger" title="Quark didn't open.">{quark.error}</Banner>}

      {!view.done && <SetupList steps={steps} label={admin ? `Set up ${org.name}` : "Getting started"} testid="setup-list" />}

      {view.done && needs.length > 0 && (
        <section className="flex flex-col gap-2.5" aria-labelledby="home-needs">
          <Heading id="home-needs" count={needs.length}>Needs you</Heading>
          {needs.map((n) => (
            <Banner key={n.id} tone={n.tone} title={n.title} testid={`need-${n.id}`}
              action={<ButtonLink {...(n.runtime ? { href: runtimeHref(n.runtime) } : link(n.page))}>{n.action}</ButtonLink>}>{n.reason}</Banner>
          ))}
        </section>
      )}

      {view.done && (
        <section className="flex flex-col gap-2.5" aria-labelledby="home-projects">
          <Heading id="home-projects" count={view.myProjects.length} right={<a className="text-link no-underline hover:underline hover:underline-offset-3" {...link("projects")}>{admin ? `All ${data.projects.length} projects` : "All projects"}</a>}>Your projects</Heading>
          <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid="home-projects-list">
            {view.myProjects.slice(0, 5).map((p) => {
              const rt = view.rows.find((r) => r.id === p.runtime);
              return (
                <div key={`${p.runtime}/${p.id}`} className="flex min-h-[52px] min-w-0 items-center gap-3 px-4 py-2">
                  <div className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate font-semibold">{p.name}</span>
                    <span className="truncate text-s text-dim">{p.status !== "ready" ? `${p.status} · ` : ""}Updated {when(p.updated_at, Date.now()).toLowerCase()}</span>
                  </div>
                  {rt && <StatePill state={rt.state} label={rt.stateLabel} className="min-w-0" />}
                  <ButtonLink href={quarkHref(p.runtime, `#/p/${encodeURIComponent(p.id)}`)} aria-label={`Open ${p.name}`}>Open</ButtonLink>
                </div>
              );
            })}
            {view.myProjects.length === 0 && (
              <EmptyState title="No projects yet" action={<Button disabled={quark.starting} onClick={() => void quark.open("#/new")}>{quark.starting ? "Starting Quark…" : "Start a project"}</Button>}>
                Projects are created in Quark. Yours will show here with their state.
              </EmptyState>
            )}
          </div>
        </section>
      )}

      {view.done && (
        <section className="flex flex-col gap-2.5" aria-labelledby="home-agents">
          <Heading id="home-agents" note={`${view.allowed.filter((a) => view.connected.has(a.harness)).length} of ${view.allowed.length} connected`}
            right={<a className="text-link no-underline hover:underline hover:underline-offset-3" {...link("account")}>Manage</a>}>Your agents</Heading>
          {myAgentRows}
          {!admin && admins.length > 0 && <p className="m-0 text-s text-dim">Admins of {org.name}: {admins.join(", ")}. They choose which agents are allowed.</p>}
        </section>
      )}

      {view.done && admin && (
        <section className="flex flex-col gap-2.5" aria-labelledby="home-month">
          <Heading id="home-month" note={monthSoFar(data.usage)} right={<a className="text-link no-underline hover:underline hover:underline-offset-3" {...link("usage")}>See usage</a>}>{org.name} this month</Heading>
          <div className="grid grid-cols-[repeat(auto-fit,minmax(200px,1fr))] gap-3">
            <StatTile label="Runtime hours" value={month === null ? "—" : hours(month)} context={myRuntime ? "Time projects were awake" : "Nothing has run yet"} />
            <StatTile label="People" value={data.members.length} context={data.invitations.length ? `${data.invitations.length} invited` : "No invitations waiting"} />
            <StatTile label="Projects" value={data.projects.length} context={`${view.rows.filter((r) => r.filter === "running").length} running now`} />
          </div>
        </section>
      )}
    </div>
  );
}

function Heading({ id, children, count, note, right }: { id: string; children: React.ReactNode; count?: number; note?: string; right?: React.ReactNode }) {
  return (
    <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
      <h2 id={id} className="m-0 text-[15px] leading-[1.4] font-semibold">{children}</h2>
      {count !== undefined && <span className="text-s text-dim tabular-nums">{count}</span>}
      {note && <span className="text-s text-dim">{note}</span>}
      {right && <span className="ml-auto text-s">{right}</span>}
    </div>
  );
}

/** "December 1 to 14", from the usage window. */
function monthSoFar(u: Usage | null): string | undefined {
  if (!u) return undefined;
  const from = new Date(u.from), to = new Date(Math.min(Date.parse(u.to), Date.now()));
  if (isNaN(from.getTime()) || isNaN(to.getTime())) return undefined;
  const month = from.toLocaleDateString(undefined, { month: "long", timeZone: "UTC" });
  return `${month} ${from.getUTCDate()} to ${to.getUTCDate()}`;
}
