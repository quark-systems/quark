// The admin console: an org's Clusters and people, from Quark Cloud's org API (cloud.ts).
// The same screens run in the desktop app and in a browser showing a Quark Cluster.
import React, { useCallback, useEffect, useState } from "react";
import { go, href } from "../nav";
import { ago, errText } from "../util";
import {
  cloud, cloudControl, invitationLink,
  type CloudCluster, type CloudOrg, type NewInvitation, type OrgInvitation, type OrgMember, type OrgRole,
} from "../cloud";
import "./admin.css";

const ROLES: OrgRole[] = ["viewer", "member", "admin"];
const ROLE_WORD: Record<OrgRole, string> = { viewer: "Viewer", member: "Member", admin: "Admin" };
/** A core heartbeats every 30 s; longer than this and it is asleep or stopped. */
const RUNNING_WITHIN_MS = 2 * 60_000;

export type AdminSection = "clusters" | "people";

/** A Cluster's state, from what Quark Cloud knows of it. */
export function clusterState(c: Pick<CloudCluster, "status" | "last_seen">, now = Date.now()): { word: string; tone: "ok" | "quiet" | "warn" } {
  if (c.status === "pending") return { word: "Starting", tone: "quiet" };
  if (c.status === "failed") return { word: "Couldn't start", tone: "warn" };
  const seen = c.last_seen ? Date.parse(c.last_seen) : NaN;
  if (isFinite(seen) && now - seen < RUNNING_WITHIN_MS) return { word: "Running", tone: "ok" };
  return { word: "Not running", tone: "warn" };
}

export function Admin({ org, section }: { org?: string; section?: string }) {
  const [orgs, setOrgs] = useState<CloudOrg[] | null>(null);
  const [me, setMe] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const control = cloudControl();
  useEffect(() => {
    if (!control) return;
    cloud.me().then((r) => { setOrgs(r.orgs); setMe(r.user.id); }).catch((e) => setErr(errText(e)));
  }, [control]);
  const current = orgs?.find((o) => o.id === org) ?? orgs?.find((o) => o.role === "admin") ?? orgs?.[0];
  const sec: AdminSection = section === "people" ? "people" : "clusters";
  if (!control) {
    return (
      <>
        <div className="header"><h1>Admin</h1></div>
        <div className="screen admin"><p className="faint" data-testid="admin-local">Sign in to Quark Cloud to manage an org's Clusters and people.</p></div>
      </>
    );
  }
  return (
    <>
      <div className="header">
        <h1>Admin</h1>
        {orgs && orgs.length > 1 && (
          <select aria-label="Org" value={current?.id ?? ""} data-testid="admin-org"
            onChange={(e) => go({ name: "admin", org: e.target.value, section: sec })}>
            {orgs.map((o) => <option key={o.id} value={o.id}>{o.name}</option>)}
          </select>
        )}
        {orgs && orgs.length === 1 && current && <span className="faint">{current.name}</span>}
        <span className="spacer" />
        {current && (
          <nav className="admin-tabs" aria-label="Admin sections">
            <a className={"btn" + (sec === "clusters" ? " on" : "")} aria-current={sec === "clusters" ? "page" : undefined}
              href={href({ name: "admin", org: current.id, section: "clusters" })} data-testid="admin-tab-clusters">Clusters</a>
            <a className={"btn" + (sec === "people" ? " on" : "")} aria-current={sec === "people" ? "page" : undefined}
              href={href({ name: "admin", org: current.id, section: "people" })} data-testid="admin-tab-people">People</a>
          </nav>
        )}
      </div>
      <div className="screen admin">
        <div className="admin-body">
          {err && <div className="admin-error" role="alert">{err}</div>}
          {!orgs && !err && <p className="faint">Loading…</p>}
          {orgs && !current && <p className="faint">You aren't in an org yet.</p>}
          {current && sec === "clusters" && <Clusters key={current.id} org={current} />}
          {current && sec === "people" && me && <People key={current.id} org={current} me={me} control={control} />}
        </div>
      </div>
    </>
  );
}

function Clusters({ org }: { org: CloudOrg }) {
  const [list, setList] = useState<CloudCluster[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const admin = org.role === "admin";
  const load = useCallback(() => {
    cloud.clusters(org.id).then((l) => { setList(l); setErr(null); }).catch((e) => setErr(errText(e)));
  }, [org.id]);
  useEffect(() => {
    load();
    const t = setInterval(load, 30_000);
    return () => clearInterval(t);
  }, [load]);
  const create = async () => {
    const name = window.prompt("Name the new Cluster", "Team")?.trim();
    if (!name) return;
    setBusy(true);
    try { await cloud.createCluster(org.id, name); load(); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const remove = async (c: CloudCluster) => {
    if (!window.confirm(`Delete ${c.name}? Its projects, files and history are deleted with it. This can't be undone.`)) return;
    setBusy(true);
    try { await cloud.deleteCluster(org.id, c.id); load(); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const states = (list ?? []).map((c) => clusterState(c));
  const count = (w: string) => states.filter((s) => s.word === w).length;
  return (
    <section className="admin-section" aria-label="Clusters">
      <div className="admin-head">
        <div>
          <h2>Clusters</h2>
          {list && (
            <p className="faint" data-testid="admin-cluster-summary">
              {list.length} Cluster{list.length === 1 ? "" : "s"} · {count("Running")} running · {count("Not running")} not running{count("Starting") ? ` · ${count("Starting")} starting` : ""}{count("Couldn't start") ? ` · ${count("Couldn't start")} couldn't start` : ""}
            </p>
          )}
        </div>
        <span className="spacer" />
        {admin && <button className="btn" onClick={create} disabled={busy} data-testid="admin-new-cluster">New Cluster</button>}
      </div>
      {err && <div className="admin-error" role="alert">{err}</div>}
      {list && list.length === 0 && <p className="faint">No Clusters yet.</p>}
      {list && list.length > 0 && (
        <table className="admin-table" data-testid="admin-clusters">
          <thead><tr><th>Cluster</th><th>State</th><th>Worker hosts</th><th>Version</th><th>Last seen</th><th>Created</th>{admin && <th aria-label="Actions" />}</tr></thead>
          <tbody>
            {list.map((c, i) => (
              <tr key={c.id} data-testid="admin-cluster">
                <td><span className="admin-strong">{c.name}</span> <span className="faint mono">{c.id}</span></td>
                <td><span className={`admin-state ${states[i].tone}`}>{states[i].word}</span></td>
                <td>{c.nodes ?? "—"}</td>
                <td className="mono">{c.version ?? "—"}</td>
                <td>{c.last_seen ? ago(c.last_seen) : "never"}</td>
                <td>{ago(c.created_at)}</td>
                {admin && <td className="admin-actions"><button className="btn small danger" onClick={() => remove(c)} disabled={busy}>Delete</button></td>}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}

function People({ org, me, control }: { org: CloudOrg; me: string; control: string }) {
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [invites, setInvites] = useState<OrgInvitation[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [login, setLogin] = useState("");
  const [role, setRole] = useState<OrgRole>("member");
  const [made, setMade] = useState<NewInvitation | null>(null);
  const admin = org.role === "admin";
  const load = useCallback(() => {
    cloud.members(org.id).then((m) => { setMembers(m); setErr(null); }).catch((e) => setErr(errText(e)));
    if (admin) cloud.invitations(org.id).then(setInvites).catch((e) => setErr(errText(e)));
  }, [org.id, admin]);
  useEffect(load, [load]);
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try { await f(); load(); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const invite = (e: React.FormEvent) => {
    e.preventDefault();
    void act(async () => { setMade(await cloud.invite(org.id, role, login.trim() || undefined)); setLogin(""); });
  };
  const link = made ? invitationLink(control, made.code) : "";
  return (
    <section className="admin-section" aria-label="People">
      <div className="admin-head">
        <div>
          <h2>People</h2>
          <p className="faint">Viewers read, members work, admins change the org. A change reaches every Cluster within 15 minutes.</p>
        </div>
      </div>
      {err && <div className="admin-error" role="alert">{err}</div>}
      {members && (
        <table className="admin-table" data-testid="admin-members">
          <thead><tr><th>Person</th><th>Role</th>{admin && <th aria-label="Actions" />}</tr></thead>
          <tbody>
            {members.map((m) => (
              <tr key={m.user.id} data-testid="admin-member">
                <td><span className="admin-strong">{m.user.name}</span>{m.user.login && <span className="faint"> @{m.user.login}</span>}{m.user.id === me && <span className="faint"> (you)</span>}</td>
                <td>
                  {admin ? (
                    <select aria-label={`Role for ${m.user.name}`} value={m.role} disabled={busy}
                      onChange={(e) => void act(() => cloud.setRole(org.id, m.user.id, e.target.value as OrgRole))}>
                      {ROLES.map((r) => <option key={r} value={r}>{ROLE_WORD[r]}</option>)}
                    </select>
                  ) : ROLE_WORD[m.role]}
                </td>
                {admin && (
                  <td className="admin-actions">
                    <button className="btn small danger" disabled={busy}
                      onClick={() => { if (window.confirm(m.user.id === me ? `Leave ${org.name}?` : `Remove ${m.user.name} from ${org.name}? Their access ends within 15 minutes.`)) void act(() => cloud.removeMember(org.id, m.user.id)); }}>
                      {m.user.id === me ? "Leave" : "Remove"}
                    </button>
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {admin && (
        <div className="admin-card">
          <h3>Invite someone</h3>
          <form className="admin-invite" onSubmit={invite}>
            <input type="text" aria-label="GitHub login (optional)" placeholder="GitHub login (optional)" value={login}
              onChange={(e) => setLogin(e.target.value)} data-testid="admin-invite-login" />
            <select aria-label="Role" value={role} onChange={(e) => setRole(e.target.value as OrgRole)}>
              {ROLES.map((r) => <option key={r} value={r}>{ROLE_WORD[r]}</option>)}
            </select>
            <button className="btn" type="submit" disabled={busy} data-testid="admin-invite">Create invitation</button>
          </form>
          <p className="faint">With a login, only that GitHub account can accept. Without one, anyone with the link can. It works for 7 days.</p>
          {made && (
            <div className="admin-made" data-testid="admin-invite-link">
              <span>Send this link. It is shown only once.</span>
              <input type="text" readOnly value={link} aria-label="Invitation link" onFocus={(e) => e.target.select()} />
              <button className="btn small" onClick={() => void navigator.clipboard?.writeText(link)}>Copy</button>
            </div>
          )}
          {invites && invites.length > 0 && (
            <table className="admin-table" data-testid="admin-invitations">
              <thead><tr><th>Waiting</th><th>Role</th><th>Sent by</th><th>Expires</th><th aria-label="Actions" /></tr></thead>
              <tbody>
                {invites.map((i) => (
                  <tr key={i.id} data-testid="admin-invitation">
                    <td>{i.login ? `@${i.login}` : "Anyone with the link"}</td>
                    <td>{ROLE_WORD[i.role]}</td>
                    <td>{i.invited_by.name}</td>
                    <td>{new Date(i.expires_at).toLocaleDateString()}</td>
                    <td className="admin-actions"><button className="btn small" disabled={busy} onClick={() => void act(async () => { await cloud.revokeInvitation(org.id, i.id); if (made?.id === i.id) setMade(null); })}>Withdraw</button></td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      )}
    </section>
  );
}
