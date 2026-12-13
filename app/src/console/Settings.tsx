// Console: Settings. The org's rules in one place, as the "Admin settings and usage" journey board
// lists them: GitHub for the org's repositories, agents the org provides everyone, how people sign
// in. Policies and usage come once Quark Cloud enforces and measures them. Agent keys go to the Quark Cluster's edge; Quark Cloud
// keeps only their last four characters.
import React, { useCallback, useEffect, useState } from "react";
import { api, type AgentPolicy, type CloudOrg, type OrgGitHub } from "./api";
import { Button, StatePill } from "./parts";

/** The agents a Cluster can run, and what each way of signing in is called for it. */
/**
 * The agents an org chooses among, with the names of their two ways in. `onCluster` is how each signs
 * in on a Quark Cluster today, from the harness manifests: Claude Code takes a token from a subscription
 * (`host_token_command`), IBM Bob and Kiro take an API key (`key_env`); the rest can't add an account
 * there yet. A policy can still be set ahead of that.
 */
export const AGENTS: { harness: string; name: string; subscription: string; apiKey: string; onCluster?: { subscription?: boolean; api_key?: boolean } }[] = [
  { harness: "claude-code", name: "Claude Code", subscription: "Claude subscription", apiKey: "Anthropic API key", onCluster: { subscription: true } },
  { harness: "codex", name: "Codex", subscription: "ChatGPT sign-in", apiKey: "OpenAI API key" },
  { harness: "kiro", name: "Kiro", subscription: "AWS Builder ID", apiKey: "Kiro API key", onCluster: { api_key: true } },
  { harness: "bob", name: "IBM Bob", subscription: "IBMid", apiKey: "Bob API key", onCluster: { api_key: true } },
  { harness: "gemini", name: "Gemini CLI", subscription: "Google sign-in", apiKey: "Gemini API key" },
  { harness: "cursor-agent", name: "Cursor", subscription: "Cursor sign-in", apiKey: "Cursor API key" },
  { harness: "opencode", name: "OpenCode", subscription: "Provider sign-in", apiKey: "Provider API key" },
  { harness: "pi", name: "Pi", subscription: "Provider sign-in", apiKey: "Provider API key" },
];

/** The org's policy for an agent; with none set, it is allowed either way. */
export function policyFor(policies: AgentPolicy[], harness: string): AgentPolicy {
  return policies.find((p) => p.harness === harness) ?? { harness, allowed: true, subscription: true, api_key: true };
}

function Section({ title, sub, children }: { title: string; sub: string; children: React.ReactNode }) {
  return (
    <section className="c-card" aria-label={title} style={{ maxWidth: 820 }}>
      <div><h2 className="heading">{title}</h2><p className="small ink-3">{sub}</p></div>
      {children}
    </section>
  );
}

export function Settings({ org }: { org: CloudOrg }) {
  const admin = org.role === "admin";
  const [gh, setGh] = useState<OrgGitHub | null>(null);
  const [policies, setPolicies] = useState<AgentPolicy[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
  const load = useCallback(() => {
    api.github(org.id).then(setGh).catch(fail);
    api.agentPolicies(org.id).then(setPolicies).catch(fail);
  }, [org.id]);
  useEffect(load, [load]);
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setErr(null);
    try { await f(); load(); } catch (e) { fail(e); } finally { setBusy(false); }
  };
  const setPolicy = (p: AgentPolicy) => {
    if (p.allowed && !p.subscription && !p.api_key) return; // keep one way to sign in
    setPolicies((all) => [...(all ?? []).filter((x) => x.harness !== p.harness), p]);
    void act(() => api.setAgentPolicy(org.id, p));
  };

  return (
    <>
      <header className="c-head"><h1 className="title">Settings</h1><span className="ink-3">{org.name}</span></header>
      {err && <div className="c-error" role="alert">{err}</div>}

      <Section title="GitHub" sub="The Quark GitHub App on the team's GitHub account. Clusters get hour-long tokens from it for the org's repositories; nobody pastes a token.">
        {!gh && <span className="ink-3">Loading…</span>}
        {gh && !gh.ready && <span className="ink-3">This Quark Cloud has no GitHub App set up yet. Whoever runs it sets one up first.</span>}
        {gh?.ready && (
          <>
            <div className="c-row" data-testid="github-link">
              {gh.installation
                ? <><StatePill state="done" label="Connected" /><span className="ink-2">Linked to <strong>{gh.installation.account}</strong></span></>
                : <><StatePill state="needs" label="Not connected" /><span className="ink-2">Agents can't reach the org's repositories yet.</span></>}
              {admin && gh.installation && <Button variant="ghost" small disabled={busy} style={{ marginLeft: "auto" }}
                onClick={() => { if (window.confirm(`Unlink ${gh.installation!.account}? Agents in ${org.name}'s Clusters lose access to its repositories.`)) void act(() => api.unlinkGitHub(org.id)); }}>Unlink</Button>}
            </div>
            {admin && (
              <div className="c-row">
                {gh.linkable.filter((i) => i.id !== gh.installation?.id).map((i) => (
                  <Button key={i.id} disabled={busy} onClick={() => void act(() => api.linkGitHub(org.id, i.id))}>Link {i.account}</Button>
                ))}
                {gh.install_url && <a className="qs-btn qs-btn-ghost" href={gh.install_url} target="_blank" rel="noreferrer">Install the App on GitHub</a>}
                <span className="small ink-3">Install it on an account or organization you own, then come back to link it.</span>
              </div>
            )}
          </>
        )}
      </Section>

      <Section title="Agents" sub="Which agents people in the org may use, and the ways they may sign in to each. Everyone signs in as themselves, in the Quark app, the first time an agent needs it; the org never holds a key.">
        <div className="c-table-box">
          <table className="c-table" data-testid="agent-policies">
            <thead><tr><th style={{ width: 180 }}>Agent</th><th style={{ width: 170 }}>Use</th><th>Ways to sign in</th></tr></thead>
            <tbody>
              {AGENTS.map((a) => {
                const p = policyFor(policies ?? [], a.harness);
                const check = (field: "subscription" | "api_key", label: string) => (
                  <label className="c-check">
                    <input type="checkbox" checked={p.allowed && p[field]} disabled={!admin || busy || !p.allowed || !policies}
                      onChange={(e) => setPolicy({ ...p, [field]: e.target.checked })} />
                    <span>{label}</span>
                    {!a.onCluster?.[field] && <span className="ink-3 small" title="People can't sign in this way on a Cluster yet">not on Clusters yet</span>}
                  </label>
                );
                return (
                  <tr key={a.harness} className={p.allowed ? undefined : "dim"}>
                    <td><span className="name">{a.name}</span></td>
                    <td>
                      {admin ? (
                        <select className="c-field" aria-label={`${a.name}: allowed`} value={p.allowed ? "yes" : "no"} disabled={busy || !policies}
                          onChange={(e) => setPolicy(e.target.value === "yes"
                            ? { ...p, allowed: true, subscription: p.subscription || !p.api_key, api_key: p.api_key }
                            : { ...p, allowed: false })}>
                          <option value="yes">Allowed</option>
                          <option value="no">Not allowed</option>
                        </select>
                      ) : <span className="ink-2">{p.allowed ? "Allowed" : "Not allowed"}</span>}
                    </td>
                    <td><div className="c-row" style={{ gap: 18 }}>{check("subscription", a.subscription)}{check("api_key", a.apiKey)}</div></td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        {admin && <span className="small ink-3">An allowed agent keeps at least one way to sign in. Each Cluster picks up a change within five minutes and refuses what it no longer allows.</span>}
      </Section>

      <Section title="Sign-in" sub="How people sign in and how long a session lasts.">
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Identity provider</span><span className="ink-2">GitHub</span></div>
        <div className="c-row"><span className="ink-3" style={{ width: 160 }}>Session</span><span className="ink-2">30 days unused; access changes reach every Cluster within 15 minutes</span></div>
        <span className="small ink-3">w3id sign-in, with groups that set roles, comes later.</span>
      </Section>

    </>
  );
}
