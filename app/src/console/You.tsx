// Console: You. The person, apart from any org: who they are, how and where they sign in, and the
// orgs they're in, with leaving one. Every role sees it.
import { useCallback, useEffect, useState } from "react";
import { api, currentSession, type CloudCluster, type CloudOrg, type CloudUser, type Identity, type MyAgent, type SignedIn } from "./api";
import { Button } from "./parts";
import { ROLE_WORD, shownRole } from "./People";
import { Section } from "./Settings";

const PROVIDER: Record<string, string> = { github: "GitHub", w3id: "w3id", test: "Test person" };

/** A device as sign-in recorded it, in words. */
export function deviceWord(d: string): string {
  if (d === "web" || d === "browser") return "Browser";
  if (d === "unknown device" || !d) return "A device";
  return d;
}

/** The sign-ins a person keeps for their projects (quark-control PERSON_AGENT_KINDS). */
export const MY_AGENTS: { kind: string; name: string; what: string; how: string }[] = [
  { kind: "claude", name: "Claude Code", what: "Claude subscription token", how: "Run claude setup-token on your computer and paste the token it prints." },
  { kind: "kiro", name: "Kiro", what: "Kiro API key", how: "Make one in Kiro's settings." },
  { kind: "bob", name: "IBM Bob", what: "Bob API key", how: "Make one in IBM Bob's settings." },
];

const RUNTIME_STATE: Record<string, string> = { active: "Ready", pending: "Starting", failed: "Couldn't start" };

function when(iso: string): string {
  const t = new Date(iso);
  return Number.isNaN(t.getTime()) ? "" : t.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

export function You({ user, orgs, open, changed }: {
  user: CloudUser;
  orgs: CloudOrg[];
  /** Opens an org in the console. */
  open: (org: string) => void;
  /** The person's orgs changed (they left one). */
  changed: () => void;
}) {
  const [ids, setIds] = useState<Identity[] | null>(null);
  const [sessions, setSessions] = useState<SignedIn[] | null>(null);
  const [agents, setAgents] = useState<{ agents: MyAgent[]; ready: boolean } | null>(null);
  const [keys, setKeys] = useState<Record<string, string>>({});
  const [runtimes, setRuntimes] = useState<{ org: CloudOrg; rt: CloudCluster }[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
  const load = useCallback(() => {
    api.identities().then(setIds).catch(fail);
    api.sessions().then(setSessions).catch(fail);
    api.myAgents().then(setAgents).catch(fail);
    Promise.all(orgs.map((o) => api.clusters(o.id).then((l) => l.filter((c) => c.created_by === user.id).map((rt) => ({ org: o, rt }))).catch(() => [])))
      .then((all) => setRuntimes(all.flat()));
  }, [orgs, user.id]);
  useEffect(load, [load]);
  const act = async (f: () => Promise<unknown>, after?: () => void) => {
    setBusy(true);
    setErr(null);
    try { await f(); (after ?? load)(); } catch (e) { fail(e); } finally { setBusy(false); }
  };
  const here = currentSession();
  const signOut = (s: SignedIn) => {
    const mine = s.id === here;
    if (mine && !window.confirm("Sign this browser out of Quark Cloud?")) return;
    void act(() => api.endSession(s.id), mine ? () => location.assign("/") : undefined);
  };
  const save = (kind: string) => {
    const key = (keys[kind] ?? "").trim();
    if (!key) return;
    void act(() => api.setMyAgent(kind, key), () => { setKeys((k) => ({ ...k, [kind]: "" })); load(); });
  };
  const remove = (a: { kind: string; name: string }) => {
    if (!window.confirm(`Remove your ${a.name} sign-in? Work in your projects that uses it stops once it finishes.`)) return;
    void act(() => api.removeMyAgent(a.kind));
  };
  const leave = (o: CloudOrg) => {
    if (!window.confirm(`Leave ${o.name}? You lose access to its projects until someone invites you again.`)) return;
    void act(() => api.removeMember(o.id, user.id), changed);
  };

  return (
    <>
      <header className="c-head"><h1 className="title">You</h1></header>
      <p className="ink-3" style={{ maxWidth: 720 }}>You, apart from any org: one account, in as many orgs as invite you.</p>
      {err && <div className="c-error" role="alert">{err}</div>}

      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <Section title="Profile" sub="From GitHub, updated each time you sign in.">
        <div data-testid="profile" className="small">
          <div><span className="ink-3">Name</span> {user.name}</div>
          {user.login && <div><span className="ink-3">GitHub</span> @{user.login}</div>}
          {ids && <div><span className="ink-3">Signs in with</span> {ids.map((i) => `${PROVIDER[i.provider] ?? i.provider}${i.login ? ` (@${i.login})` : ""}`).join(", ") || "nothing"}</div>}
        </div>
      </Section>

      <Section title="Your orgs" sub="An org's last owner can't leave it: make someone else an owner first, or delete the org in its Settings.">
        <div className="c-table-box">
          <table className="c-table" data-testid="my-orgs">
            <thead><tr><th>Org</th><th style={{ width: 140 }}>Your role</th><th style={{ width: 200 }} aria-label="Actions" /></tr></thead>
            <tbody>
              {orgs.map((o) => (
                <tr key={o.id}>
                  <td>{o.name}{o.slug && <span className="ink-3"> · {o.slug}</span>}</td>
                  <td>{ROLE_WORD[shownRole(o)]}</td>
                  <td style={{ textAlign: "right" }}>
                    <Button small onClick={() => open(o.id)}>Open</Button>{" "}
                    <Button small disabled={busy} onClick={() => leave(o)}>Leave</Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Section>

      <Section title="Your sign-ins" sub="Agents in every project you own sign in as you with these. Each is sealed where your projects reach the internet and added to their requests there: it never enters a project, and Quark Cloud keeps only its last four characters.">
        {agents && !agents.ready && <span className="ink-3">This Quark Cloud has no Quark Cluster to keep sign-ins.</span>}
        {agents?.ready && (
          <div className="c-table-box">
            <table className="c-table" data-testid="my-agents">
              <thead><tr><th style={{ width: 150 }}>Agent</th><th style={{ width: 240 }}>Saved</th><th>Replace or add</th><th style={{ width: 110 }} aria-label="Actions" /></tr></thead>
              <tbody>
                {MY_AGENTS.map((a) => {
                  const saved = agents.agents.find((x) => x.kind === a.kind);
                  return (
                    <tr key={a.kind}>
                      <td><span className="name">{a.name}</span></td>
                      <td>{saved
                        ? <span>{a.what} ending {saved.hint}{saved.since && <span className="ink-3"> · {when(saved.since)}</span>}</span>
                        : <span className="ink-3">None</span>}</td>
                      <td>
                        <form className="c-row" onSubmit={(e) => { e.preventDefault(); save(a.kind); }}>
                          <input className="c-field" type="password" autoComplete="off" style={{ width: 260 }} aria-label={`${a.name}: ${a.what}`}
                            placeholder={a.what} value={keys[a.kind] ?? ""} disabled={busy}
                            onChange={(e) => setKeys((k) => ({ ...k, [a.kind]: e.target.value }))} />
                          <Button small type="submit" disabled={busy || !(keys[a.kind] ?? "").trim()}>Save</Button>
                          <span className="small ink-3">{a.how}</span>
                        </form>
                      </td>
                      <td style={{ textAlign: "right" }}>{saved && <Button small disabled={busy} onClick={() => remove(a)}>Remove</Button>}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Section>

      <Section title="Your runtimes" sub="Where your projects run: one in each org, holding all your projects there, only yours to open. It sleeps when idle and wakes on its next use; New project on Projects starts it.">
        <div className="c-table-box">
          <table className="c-table" data-testid="my-runtimes">
            <thead><tr><th>Runtime</th><th style={{ width: 180 }}>Org</th><th style={{ width: 140 }}>State</th><th style={{ width: 120 }} aria-label="Actions" /></tr></thead>
            <tbody>
              {runtimes === null && <tr><td colSpan={4} className="ink-3">Loading…</td></tr>}
              {runtimes?.length === 0 && <tr><td colSpan={4} className="ink-3">None yet.</td></tr>}
              {runtimes?.map(({ org, rt }) => (
                <tr key={rt.id}>
                  <td>{rt.name}</td>
                  <td>{org.name}</td>
                  <td>{RUNTIME_STATE[rt.status] ?? rt.status}</td>
                  <td style={{ textAlign: "right" }}>{rt.status === "active" && <a className="qs-btn qs-btn-secondary qs-btn-sm" href={`/dp/${encodeURIComponent(rt.id)}/`}>Open</a>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Section>

      <Section title="Where you're signed in" sub="Signing a device out stops it within a few minutes, when its current token runs out.">
        <div className="c-table-box">
          <table className="c-table" data-testid="sessions">
            <thead><tr><th>Device</th><th style={{ width: 200 }}>Signed in</th><th style={{ width: 200 }}>Last active</th><th style={{ width: 120 }} aria-label="Actions" /></tr></thead>
            <tbody>
              {sessions === null && <tr><td colSpan={4} className="ink-3">Loading…</td></tr>}
              {sessions?.map((s) => (
                <tr key={s.id}>
                  <td>{deviceWord(s.device)}{s.id === here && <span className="label" style={{ marginLeft: 8 }}>This browser</span>}</td>
                  <td>{when(s.since)}</td>
                  <td>{when(s.last)}</td>
                  <td style={{ textAlign: "right" }}><Button small disabled={busy} onClick={() => signOut(s)}>Sign out</Button></td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </Section>
      </div>
    </>
  );
}
