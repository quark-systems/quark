// Console: People. Who is in the org and in what role, invitations by link or GitHub login, and
// removing someone, as the "User management" journey board describes, in the console's layout.
import React, { useCallback, useEffect, useState } from "react";
import { api, type CloudCluster, type CloudOrg, type NewInvitation, type OrgInvitation, type OrgMember, type OrgRole } from "./api";
import { Button } from "./parts";

const ROLES: OrgRole[] = ["viewer", "member", "admin"];
export const ROLE_WORD: Record<OrgRole | "owner", string> = { viewer: "Viewer", member: "Member", admin: "Admin", owner: "Owner" };

/** A member's role as the org shows it: owner above admin. */
export function shownRole(m: { role: OrgRole; owner?: boolean }): OrgRole | "owner" {
  return m.owner ? "owner" : m.role;
}

/** The link an invited person opens to accept. */
export function invitationLink(origin: string, code: string): string {
  return `${origin.replace(/\/$/, "")}/invite/${encodeURIComponent(code)}`;
}

export function People({ org, me }: { org: CloudOrg; me: string }) {
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [clusters, setClusters] = useState<CloudCluster[]>([]);
  const [invites, setInvites] = useState<OrgInvitation[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [login, setLogin] = useState("");
  const [role, setRole] = useState<OrgRole>("member");
  const [made, setMade] = useState<NewInvitation | null>(null);
  const admin = org.role === "admin";
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
  const load = useCallback(() => {
    api.members(org.id).then((m) => { setMembers(m); setErr(null); }).catch(fail);
    api.clusters(org.id).then(setClusters).catch(() => {});
    if (admin) api.invitations(org.id).then(setInvites).catch(fail);
  }, [org.id, admin]);
  useEffect(load, [load]);
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try { await f(); load(); } catch (e) { fail(e); } finally { setBusy(false); }
  };
  const invite = (e: React.FormEvent) => {
    e.preventDefault();
    void act(async () => { setMade(await api.invite(org.id, role, login.trim() || undefined)); setLogin(""); });
  };
  const link = made ? invitationLink(location.origin, made.code) : "";
  const owned = (id: string) => clusters.filter((c) => c.created_by === id).length;
  const n = members?.length ?? 0;

  return (
    <>
      <header className="c-head">
        <h1 className="title">People</h1>
        {members && <span className="ink-3">{n} {n === 1 ? "person" : "people"}{invites && invites.length ? ` · ${invites.length} invited` : ""}</span>}
      </header>
      <p className="ink-3" style={{ maxWidth: 720 }}>Viewers read, members work, admins run the org's projects, people and tools, and owners also name and delete the org. A change reaches every project within 15 minutes.</p>
      {err && <div className="c-error" role="alert">{err}</div>}
      <div className="c-table-box">
        <table className="c-table" data-testid="members">
          <thead><tr><th>Person</th><th style={{ width: 180 }}>Role</th><th style={{ width: 140 }}>Projects</th>{admin && <th style={{ width: 110 }} aria-label="Actions" />}</tr></thead>
          <tbody>
            {(members ?? []).map((m) => (
              <tr key={m.user.id} data-testid="member">
                <td><span className="name">{m.user.name}</span>{m.user.login && <span className="ink-4"> @{m.user.login}</span>}{m.user.id === me && <span className="ink-4"> (you)</span>}</td>
                <td>
                  {admin && (org.owner || !m.owner) ? (
                    <select className="c-field" aria-label={`Role for ${m.user.name}`} value={shownRole(m)} disabled={busy}
                      onChange={(e) => {
                        const to = e.target.value as OrgRole | "owner";
                        void act(() => to === "owner" ? api.setOwner(org.id, m.user.id, true) : api.setRole(org.id, m.user.id, to));
                      }}>
                      {ROLES.map((r) => <option key={r} value={r}>{ROLE_WORD[r]}</option>)}
                      {org.owner && <option value="owner">Owner</option>}
                    </select>
                  ) : <span className="ink-2">{ROLE_WORD[shownRole(m)]}</span>}
                </td>
                <td className="ink-2">{owned(m.user.id)}</td>
                {admin && (
                  <td className="actions">
                    {(m.user.id === me || org.owner || !m.owner) && <Button variant="ghost" small disabled={busy}
                      onClick={() => { if (window.confirm(m.user.id === me ? `Leave ${org.name}?` : `Remove ${m.user.name} from ${org.name}? Their access ends within 15 minutes.`)) void act(() => api.removeMember(org.id, m.user.id)); }}>
                      {m.user.id === me ? "Leave" : "Remove"}
                    </Button>}
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
        {!members && !err && <div className="c-empty">Loading…</div>}
      </div>
      {admin && (
        <section className="c-card" aria-label="Invite">
          <span className="heading">Invite someone</span>
          <form className="c-row" onSubmit={invite}>
            <input className="c-field" style={{ width: 260 }} aria-label="GitHub login (optional)" placeholder="GitHub login (optional)" value={login}
              onChange={(e) => setLogin(e.target.value)} data-testid="invite-login" />
            <select className="c-field" aria-label="Role" value={role} onChange={(e) => setRole(e.target.value as OrgRole)}>
              {ROLES.map((r) => <option key={r} value={r}>{ROLE_WORD[r]}</option>)}
            </select>
            <Button variant="primary" type="submit" disabled={busy} data-testid="invite">Invite as {ROLE_WORD[role].toLowerCase()}</Button>
          </form>
          <span className="small ink-3">With a login, only that GitHub account can accept. Without one, anyone with the link can. It works for 7 days.</span>
          {made && (
            <div className="c-made" data-testid="invite-link">
              <span className="small ink-2">Send this link. It's shown only once.</span>
              <input className="c-field" readOnly value={link} aria-label="Invitation link" onFocus={(e) => e.target.select()} />
              <Button small onClick={() => void navigator.clipboard?.writeText(link)}>Copy</Button>
            </div>
          )}
          {invites && invites.length > 0 && (
            <div className="c-table-box">
              <table className="c-table" data-testid="invitations">
                <thead><tr><th>Waiting</th><th style={{ width: 120 }}>Role</th><th style={{ width: 180 }}>Sent by</th><th style={{ width: 140 }}>Expires</th><th style={{ width: 110 }} aria-label="Actions" /></tr></thead>
                <tbody>
                  {invites.map((i) => (
                    <tr key={i.id} data-testid="invitation">
                      <td className="ink-2">{i.login ? `@${i.login}` : "Anyone with the link"}</td>
                      <td className="ink-2">{ROLE_WORD[i.role]}</td>
                      <td className="ink-2">{i.invited_by.name}</td>
                      <td className="ink-3">{new Date(i.expires_at).toLocaleDateString()}</td>
                      <td className="actions"><Button variant="ghost" small disabled={busy} onClick={() => void act(async () => { await api.revokeInvitation(org.id, i.id); if (made?.id === i.id) setMade(null); })}>Withdraw</Button></td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      )}
    </>
  );
}
