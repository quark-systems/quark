// Console: Agents (admins and owners). Which coding agents people in the org may use, and the ways
// they may sign in to each. One row per agent with one switch. Turning on an agent that has a
// license asks the admin to accept it once for the org; turning off one that people use says who
// is affected first. People always connect an agent as themselves; the org holds no key.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { AGENTS } from "../agentCatalog";
import { AgentRow, Banner, Button, Dialog, Drawer, PersonMark, QuarkLoader, Spinner, useToast, type AgentMethod } from "../ui";
import { api, type AgentConsent, type AgentLicense, type AgentPerson, type AgentPolicy, type CloudCluster, type CloudOrg, type OrgMember } from "./api";
import { PageHead, SectionHead } from "./kit";

/** The agents that can run in a project, each with only the ways it can sign in there. */
export const PROJECT_AGENTS = AGENTS.filter((a) => a.onCluster?.subscription || a.onCluster?.api_key);

/** The org's policy for an agent; with none set, it is allowed either way. */
export function policyFor(policies: AgentPolicy[], harness: string): AgentPolicy {
  return policies.find((p) => p.harness === harness) ?? { harness, allowed: true, subscription: true, api_key: true };
}

/** One-time agreements an agent asks for on its first run on each machine; an admin accepts them once for the org. */
export const AGENT_CONSENTS = [{ harness: "bob", consent: "license", name: "IBM Bob", short: "Bob", vendor: "IBM", title: "IBM Bob license" }];

/** Who makes each agent. */
export const VENDOR: Record<string, string> = {
  "claude-code": "Anthropic", kiro: "AWS", bob: "IBM", codex: "OpenAI", gemini: "Google", "cursor-agent": "Cursor", opencode: "Open source", pi: "Open source",
};

/** "4 of 5 people connected", "1 person connected" when the org's size is not known. */
export function connectedLine(connected: number, people: number | null): string {
  if (people === null || people < connected) return `${connected} ${connected === 1 ? "person" : "people"} connected`;
  return `${connected} of ${people} ${people === 1 ? "person" : "people"} connected`;
}

/** The first names of the people who connected an agent, for the sentence that says who is affected: "Sam Rivera", "Sam Rivera and Leo Marsh", "Sam Rivera, Leo Marsh and 2 more". */
export function nameList(names: string[]): string {
  if (names.length <= 1) return names[0] ?? "";
  if (names.length === 2) return `${names[0]} and ${names[1]}`;
  if (names.length === 3) return `${names[0]}, ${names[1]} and ${names[2]}`;
  return `${names[0]}, ${names[1]} and ${names.length - 2} more`;
}

const METHOD_WORD = { subscription: "Subscription", api_key: "API key" } as const;
const day = (ts?: string | null) => ts ? new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" }) : null;

interface Data { policies: AgentPolicy[]; consents: AgentConsent[]; members: OrgMember[] | null; runtimes: CloudCluster[] }

export function Agents({ org, me }: { org: CloudOrg; me?: string }) {
  const toast = useToast();
  const [data, setData] = useState<Data | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [licensing, setLicensing] = useState<(typeof AGENT_CONSENTS)[number] | null>(null);
  const [turningOff, setTurningOff] = useState<string | null>(null);
  const [who, setWho] = useState<string | null>(null);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));

  const load = useCallback(async () => {
    try {
      const [policies, consents, members, runtimes] = await Promise.all([
        api.agentPolicies(org.id), api.agentConsents(org.id).catch(() => []), api.members(org.id).catch(() => null), api.clusters(org.id).catch(() => []),
      ]);
      setData({ policies, consents, members, runtimes });
      setErr(null);
    } catch (e) { fail(e); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);

  const save = async (before: AgentPolicy, next: AgentPolicy, said?: string) => {
    setBusy(next.harness);
    try {
      await api.setAgentPolicy(org.id, next);
      await load();
      if (said) toast(said, { undo: () => { void api.setAgentPolicy(org.id, before).then(load, fail); } });
    } catch (e) { fail(e); } finally { setBusy(null); }
  };

  const rows = useMemo(() => PROJECT_AGENTS.map((a) => {
    const p = policyFor(data?.policies ?? [], a.harness);
    const license = AGENT_CONSENTS.find((c) => c.harness === a.harness);
    const accepted = !!license && !!data?.consents.some((c) => c.harness === a.harness && c.consent === license.consent);
    const people = p.people?.filter((x) => x.method) ?? null;
    return { a, p, license, accepted, people, connected: p.connected ?? people?.length ?? null };
  }), [data]);

  if (err && !data) return <Banner tone="danger" title="Agents didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>;
  if (!data) return <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading Agents" /></div>;

  const size = data.members?.length ?? null;
  const mine = data.runtimes.find((c) => c.created_by === me && c.status === "active");
  const row = (harness: string | null) => rows.find((r) => r.a.harness === harness);
  const off = row(turningOff);
  const seen = row(who);

  const toggle = (r: (typeof rows)[number], on: boolean) => {
    if (on && r.license && !r.accepted) { setLicensing(r.license); return; }
    if (!on && (r.connected ?? 0) > 0) { setTurningOff(r.a.harness); return; }
    // An agent turned on keeps a way to sign in that works in a project.
    const next = on ? { ...r.p, allowed: true, subscription: r.p.subscription || !r.a.onCluster?.api_key, api_key: r.p.api_key || !r.a.onCluster?.subscription } : { ...r.p, allowed: false };
    void save(r.p, next, `${r.a.name} is ${on ? "on" : "off"} for ${org.name}`);
  };

  const on = rows.filter((r) => r.p.allowed).length;
  const coming = AGENTS.filter((a) => !PROJECT_AGENTS.includes(a));

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="agents">
      <PageHead title="Agents" sub={`Choose which coding agents people in ${org.name} may use.`} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      <p className="m-0 max-w-[720px] text-dim">People always sign in to an agent with <strong className="font-semibold text-fg">their own account</strong>. {org.name} never holds a shared key, and nothing is billed through Quark.</p>

      <section className="flex flex-col gap-2.5" aria-labelledby="agents-on-cloud">
        <SectionHead id="agents-on-cloud" note={`${on} of ${rows.length} on`}>Available on Quark Cloud</SectionHead>
        <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid="agent-policies">
          {rows.map((r) => {
            const methods: AgentMethod[] = (["subscription", "api_key"] as const).map((f) => ({
              id: f, label: METHOD_WORD[f], checked: !!r.a.onCluster?.[f] && r.p[f],
              unavailable: r.a.onCluster?.[f] ? undefined : `${r.a.name} can't sign in this way on Quark Cloud yet.`,
            }));
            const vendor = VENDOR[r.a.harness] ?? r.a.name;
            const status = !r.p.allowed
              ? `${vendor} · Off.${r.license && !r.accepted ? ` Turning it on asks you to accept ${r.license.vendor}'s license once for the org.` : ""}`
              : r.connected === null ? vendor
              : <>{vendor} · {r.p.people
                  ? <button type="button" data-testid={`agent-who-${r.a.harness}`} onClick={() => setWho(r.a.harness)}
                      className="cursor-pointer rounded-s border-0 bg-transparent p-0 font-sans text-s text-link hover:underline hover:underline-offset-3 focus-visible:outline-2 focus-visible:outline-accent">{connectedLine(r.connected, size)}</button>
                  : connectedLine(r.connected, size)}</>;
            return <AgentRow key={r.a.harness} mode="admin" harness={r.a.harness} name={r.a.name} on={r.p.allowed} busy={busy === r.a.harness}
              status={status} methods={methods} onToggle={(next) => toggle(r, next)}
              onMethodChange={(id, checked) => void save(r.p, { ...r.p, [id]: checked })} />;
          })}
        </div>
        <p className="m-0 text-s text-dim">An agent that is on keeps at least one way to sign in. Each project picks up a change within five minutes and refuses what it no longer allows.</p>
      </section>

      <section className="flex flex-col gap-2.5" aria-labelledby="agents-coming">
        <SectionHead id="agents-coming" note="These work in Quark on your own computer today.">Not on Quark Cloud yet</SectionHead>
        <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid="agents-coming">
          {coming.map((a) => <AgentRow key={a.harness} mode="coming" harness={a.harness} name={a.name} status={VENDOR[a.harness] ?? ""} />)}
        </div>
      </section>

      {licensing && <LicenseDialog org={org} item={licensing} runtime={mine?.id} onClose={() => setLicensing(null)}
        accepted={async () => {
          const r = row(licensing.harness)!;
          await api.giveAgentConsent(org.id, licensing.harness, licensing.consent);
          await api.setAgentPolicy(org.id, { ...r.p, allowed: true, subscription: r.p.subscription || !r.a.onCluster?.api_key, api_key: r.p.api_key || !r.a.onCluster?.subscription });
          await load();
          toast(`${licensing.name} is on for ${org.name}`);
        }} />}

      <Dialog open={!!off} onOpenChange={(o) => { if (!o) setTurningOff(null); }} testid="agent-turn-off" danger
        title={`Turn off ${off?.a.name ?? "this agent"}?`} keep={`Keep ${off?.a.name ?? "it"} on`} action={`Turn off ${off?.a.name ?? ""}`} running="Turning off…"
        consequences={["Work that is running now finishes.", `New work can no longer start with ${off?.a.name}.`,
          `${off?.people?.length === 1 ? `${off.people[0].user.name.split(/\s+/)[0]}'s connection is` : "People's connections are"} kept. Turning ${off?.a.name} back on restores ${off?.people?.length === 1 ? "it" : "them"}.`]}
        onAction={async () => {
          if (!off) return;
          await api.setAgentPolicy(org.id, { ...off.p, allowed: false });
          await load();
          setTurningOff(null);
          toast(`${off.a.name} is off for ${org.name}`, { undo: () => { void api.setAgentPolicy(org.id, off.p).then(load, fail); } });
        }}>
        {off && <>{off.connected} {off.connected === 1 ? "person has" : "people have"} {off.a.name} connected{off.people?.length ? `: ${nameList(off.people.map((x) => x.user.name))}` : ""}.</>}
      </Dialog>

      <Drawer open={!!seen} onOpenChange={(o) => { if (!o) setWho(null); }} kicker="Agent" title={seen?.a.name ?? ""} testid="agent-who">
        {seen && <WhoIsConnected people={seen.p.people ?? []} line={connectedLine(seen.connected ?? 0, size)} />}
      </Drawer>
    </div>
  );
}

/** Everyone in the org and how each connected the agent, connected people first. */
function WhoIsConnected({ people, line }: { people: AgentPerson[]; line: string }) {
  const sorted = [...people].sort((a, b) => Number(!!b.method) - Number(!!a.method) || a.user.name.localeCompare(b.user.name));
  return (
    <div className="flex flex-col gap-3">
      <span className="text-dim">{line}</span>
      <ul className="m-0 flex list-none flex-col p-0 [&>*+*]:border-t [&>*+*]:border-line">
        {sorted.map((x) => (
          <li key={x.user.id} className="flex min-w-0 items-center gap-2.5 py-2" data-testid="agent-person">
            <PersonMark name={x.user.name} login={x.user.login} avatarUrl={x.user.avatar_url} />
            <span className="min-w-0 flex-1 truncate font-medium">{x.user.name}</span>
            <span className="flex-none text-s text-dim">{x.method ? [METHOD_WORD[x.method], day(x.connected_at)].filter(Boolean).join(" · ") : "Not connected"}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Accepting an agent's license for the org, then turning the agent on. Its text comes from Quark Cloud, or from the admin's own runtime where Quark Cloud doesn't hold it. */
function LicenseDialog({ org, item, runtime, onClose, accepted }: {
  org: CloudOrg; item: (typeof AGENT_CONSENTS)[number]; runtime?: string; onClose: () => void; accepted: () => Promise<void>;
}) {
  const [license, setLicense] = useState<AgentLicense | null | "loading">("loading");
  const [agree, setAgree] = useState(false);
  useEffect(() => {
    let live = true;
    void (async () => {
      let l = await api.agentLicense(org.id, item.harness, item.consent);
      if (!l?.summary && !l?.text && runtime) l = await api.runtimeConsent(runtime, item.harness, item.consent).then((c) => c.text ? { title: c.title, text: c.text } : l, () => l);
      if (live) setLicense(l?.summary || l?.text ? l : null);
    })();
    return () => { live = false; };
  }, [org.id, item, runtime]);
  const readable = license !== "loading" && license !== null;
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="agent-license"
      title={`Turn on ${item.name} for ${org.name}?`} keep={`Keep ${item.short} off`} action={`Accept and turn on ${item.short}`} running="Turning on…"
      canAct={readable && agree} onAction={accepted}>
      <div className="flex flex-col gap-3">
        <p className="m-0 text-dim">{item.vendor} asks each org to accept its license once. Quark records that you accepted it and applies it for everyone, so nobody is asked again.</p>
        {license === "loading" && <Spinner label={`Getting the ${item.title}`} />}
        {license === null && <Banner tone="info" title={`The ${item.title} can't be shown yet.`}>
          {runtime ? "Your runtime had no copy of it to show. Try again in a minute." : "Its text comes with the agent in your runtime, and you have none yet. Create a project first, then turn the agent on here."}
        </Banner>}
        {readable && (
          <div className="flex flex-col gap-1.5 rounded-m border border-line bg-surface-1 p-3" data-testid="agent-license-text">
            <span className="font-semibold">{license.title || item.title}</span>
            {(license.version || license.date) && <span className="text-s text-dim">{[license.version && `Version ${license.version}`, license.date && `dated ${day(license.date)}`].filter(Boolean).join(", ")}</span>}
            {license.summary && <p className="m-0 text-s">{license.summary}</p>}
            {license.text && <pre tabIndex={0} aria-label={item.title} className="m-0 max-h-[220px] overflow-auto font-sans text-s whitespace-pre-wrap text-dim">{license.text}</pre>}
            {license.url && <a className="text-s text-link no-underline hover:underline hover:underline-offset-3" href={license.url} target="_blank" rel="noreferrer">Read the full license</a>}
          </div>
        )}
        <label className={`flex items-center gap-2 ${readable ? "cursor-pointer" : "opacity-50"}`}>
          <input type="checkbox" className="size-4 accent-[var(--accent)]" checked={agree} disabled={!readable} onChange={(e) => setAgree(e.target.checked)} data-testid="agent-license-agree" />
          <span>I accept the {item.title} for {org.name}</span>
        </label>
      </div>
    </Dialog>
  );
}
