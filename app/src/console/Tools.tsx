// Console: Tools. Every kind of tool the org's Clusters use, managed in one place, a section for each
// kind: agents (which are allowed, and how people sign in to each), source control (the GitHub App),
// issue trackers and clouds. People always sign in to a tool as themselves; the org holds no key.
import { AGENTS } from "../agentCatalog";
import React, { useCallback, useEffect, useState } from "react";
import { api, type AgentPolicy, type CloudOrg, type OrgGitHub } from "./api";
import { Button, StatePill } from "./parts";
import { Section } from "./Settings";

/** The org's policy for an agent; with none set, it is allowed either way. */
export function policyFor(policies: AgentPolicy[], harness: string): AgentPolicy {
  return policies.find((p) => p.harness === harness) ?? { harness, allowed: true, subscription: true, api_key: true };
}

export function Tools({ org }: { org: CloudOrg }) {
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
      <header className="c-head"><h1 className="title">Tools</h1><span className="ink-3">What agents in {org.name}'s Clusters can use, and how people sign in to each</span></header>
      {err && <div className="c-error" role="alert">{err}</div>}

      <Section title="Agents" sub="They run coordinators and workers. Choose which agents people in the org may use, and the ways they may sign in to each. Everyone signs in as themselves in the Quark app; the org never holds a key.">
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

      <Section title="Source control" sub="GitHub, through the Quark GitHub App on the team's GitHub account. Clusters get hour-long tokens from it for the org's repositories; nobody pastes a token.">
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

      <Section title="Issue trackers" sub="Where a Project's issues can live besides Quark's own. Each Project picks one in its settings in the Quark app, and each person signs in to it as themselves.">
        <Catalog rows={[
          { name: "GitHub Issues", what: "Issues in the Project's repositories", how: "Through the org's GitHub App", state: "Per Project" },
          { name: "Jira", what: "Atlassian's issue tracker", how: "Each person · API token", state: "Per Project" },
          { name: "Linear", what: "Linear's issue tracker", how: "Each person · API key", state: "Per Project" },
        ]} />
      </Section>

      <Section title="Clouds" sub="Cloud command lines agents may use in a Cluster, each signed in as the person who started the work.">
        <Catalog rows={[
          { name: "AWS", what: "aws, and tools that use it such as terraform", how: "Each person · SSO", state: "Not on Clusters yet" },
          { name: "Google Cloud", what: "gcloud", how: "Each person · sign-in", state: "Not on Clusters yet" },
          { name: "Azure", what: "az", how: "Each person · sign-in", state: "Not on Clusters yet" },
        ]} />
      </Section>
    </>
  );
}

/** A section's tools as a read-only table, for kinds the console can't manage yet. */
function Catalog({ rows }: { rows: { name: string; what: string; how: string; state: string }[] }) {
  return (
    <div className="c-table-box">
      <table className="c-table">
        <thead><tr><th style={{ width: 180 }}>Tool</th><th>What it does</th><th style={{ width: 220 }}>How people sign in</th><th style={{ width: 170 }}>Status</th></tr></thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.name}><td><span className="name">{r.name}</span></td><td className="ink-2">{r.what}</td><td className="ink-2">{r.how}</td><td className="ink-3">{r.state}</td></tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
