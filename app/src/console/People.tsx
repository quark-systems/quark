// Console: People. Who is in the org and what they can do. Admins invite people, change roles and
// remove people; owners also make and unmake owners. Members never see this page. A role change
// saves at once and says so in a toast with Undo; anything that takes access away asks first.
import React, { useCallback, useEffect, useState } from "react";
import { Badge, Banner, Button, CopyField, Dialog, EmptyState, Field, Icon, IconButton, Menu, PersonMark, QuarkLoader, RolePicker, ROLES, SecretBox, StatePill, TokenInput, buttonClass, inviteeKind, useToast, type MenuGroup, type OrgRole as PickedRole } from "../ui";
import { HarnessLogo } from "../components/WorkerCard/HarnessLogo";
import { harnessMark } from "../components/WorkerCard/harnessMarks";
import { api, ownerId, type CloudOrg, type NewInvitation, type OrgInvitation, type OrgMember, type OrgProject, type OrgRole } from "./api";
import { Table, Td, PageHead, SectionHead, lastActive } from "./kit";

export const ROLE_WORD: Record<OrgRole | "owner", string> = { viewer: "Member", member: "Member", admin: "Admin", owner: "Owner" };

/** A member's role as the org shows it: owner above admin. */
export function shownRole(m: { role: OrgRole; owner?: boolean }): OrgRole | "owner" {
  return m.owner ? "owner" : m.role;
}

/** The link an invited person opens to accept. */
export function invitationLink(origin: string, code: string): string {
  return `${origin.replace(/\/$/, "")}/invite/${encodeURIComponent(code)}`;
}

/** The role a person holds, as one of the three the console offers. */
function picked(m: { role: OrgRole; owner?: boolean }): PickedRole {
  return m.owner ? "owner" : m.role === "admin" ? "admin" : "member";
}

/** "an admin", "a member", "an owner". */
function aRole(r: PickedRole): string {
  return r === "member" ? "a member" : `an ${r}`;
}

type Ask =
  | { kind: "remove"; member: OrgMember }
  | { kind: "leave" }
  | { kind: "owner"; member: OrgMember; to: PickedRole }
  | { kind: "withdraw"; invitation: OrgInvitation }
  | { kind: "renew"; invitation: OrgInvitation };

/** Who an invitation is for: "@ravi-shah", "jo@acme.example", or anyone. */
export function invitee(i: { login?: string | null; email?: string | null }): string {
  return i.login ? `@${i.login}` : i.email ?? "Anyone with the link";
}

/** A date 30 days on, as people read it: "Jan 14". A removed person's projects are kept until then. */
export function keptUntil(now = Date.now()): string {
  return new Date(now + 30 * 86_400_000).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

export function People({ org, me, left }: { org: CloudOrg; me: string; /** The person left the org. */ left?: () => void }) {
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [projects, setProjects] = useState<OrgProject[]>([]);
  const [invites, setInvites] = useState<OrgInvitation[]>([]);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [inviting, setInviting] = useState(false);
  const [renewed, setRenewed] = useState<{ invitation: OrgInvitation; fresh: NewInvitation } | null>(null);
  const toast = useToast();
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));

  const load = useCallback(async () => {
    try {
      const [m, i, p] = await Promise.all([api.members(org.id), api.invitations(org.id), api.projects(org.id).catch(() => [])]);
      setMembers(m); setInvites(i); setProjects(p); setErr(null);
    } catch (e) { fail(e); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);

  const setRole = async (m: OrgMember, to: "member" | "admin", undoable = true) => {
    const from = m.role === "admin" ? "admin" : "member";
    setBusy(m.user.id);
    try {
      await api.setRole(org.id, m.user.id, to);
      await load();
      toast(`${m.user.name} is now ${aRole(to)}`, undoable ? { undo: () => void setRole({ ...m, role: to }, from, false) } : undefined);
    } catch (e) { fail(e); } finally { setBusy(null); }
  };
  /** Menus close and hand focus back before a dialog opens, so the dialog can return focus to the row. */
  const later = (a: Ask) => setTimeout(() => setAsk(a), 0);

  const pickRole = (m: OrgMember, to: PickedRole) => {
    const from = picked(m);
    if (to === from) return;
    // Making an owner, or lowering one, changes who can delete the org: that asks first.
    if (to === "owner" || from === "owner") later({ kind: "owner", member: m, to });
    else void setRole(m, to);
  };

  if (!members) {
    return err ? <Banner tone="danger" title="People didn't load." action={<Button onClick={() => void load()}>Try again</Button>}>{err}</Banner>
      : <div className="grid flex-1 place-items-center"><QuarkLoader compact title="Loading people" /></div>;
  }

  const owned = (id: string) => members.find((m) => m.user.id === id)?.projects ?? projects.filter((p) => ownerId(p) === id).length;
  // Quark Cloud says which agents each person connected; one from before that leaves the column out.
  const showAgents = members.some((m) => m.agents !== undefined);
  const owners = members.filter((m) => m.owner).length;
  const askName = ask && "member" in ask ? ask.member.user.name : "";
  const askFirst = askName.split(/\s+/)[0];

  return (
    <div className="flex w-full max-w-[1040px] flex-col gap-5" data-testid="people">
      <PageHead title="People" sub={`Who is in ${org.name} and what they can do.`}
        action={<Button kind="primary" onClick={() => setInviting(true)} data-testid="invite-open">Invite people</Button>} />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}

      <section className="flex flex-col gap-2.5">
        <SectionHead count={members.length}>Members</SectionHead>
        <Table label={`Members of ${org.name}`} testid="members"
          head={[{ label: "Person" }, { label: "Role" }, ...(showAgents ? [{ label: "Agents" }] : []), { label: "Projects" }, { label: "Last active" }, { label: "Actions", hidden: true }]}>
          {members.map((m) => {
            const mine = m.user.id === me;
            // Admins manage members and admins; only owners manage owners.
            const mayChange = !mine && (!!org.owner || !m.owner);
            const roleGroups: MenuGroup[] = [{ label: "Role", actions: ROLES.filter((r) => r.value !== "owner" || org.owner).map((r) => ({
              label: r.value === "owner" && !m.owner ? "Owner…" : r.label, description: r.short, testid: `role-${r.value}`,
              icon: picked(m) === r.value ? <Icon name="check" size={14} /> : undefined, onSelect: () => pickRole(m, r.value),
            })) }];
            const rowGroups: MenuGroup[] = [
              ...(m.user.login ? [{ actions: [{ label: "Copy GitHub profile link", onSelect: () => {
                void navigator.clipboard.writeText(`https://github.com/${m.user.login}`).then(() => toast("GitHub profile link copied")).catch(() => {});
              } }] }] : []),
              { actions: [mine
                ? { label: `Leave ${org.name}…`, danger: true, testid: "member-leave", disabled: !!m.owner && owners === 1, description: m.owner && owners === 1 ? "Make someone else an owner first." : undefined, onSelect: () => later({ kind: "leave" }) }
                : { label: "Remove from org…", danger: true, testid: "member-remove", onSelect: () => later({ kind: "remove", member: m }) }] },
            ];
            return (
              <tr key={m.user.id} data-testid="member">
                <Td grow>
                  <span className="flex min-w-0 items-center gap-2.5">
                    <PersonMark name={m.user.name} login={m.user.login} avatarUrl={m.user.avatar_url} />
                    <span className="flex min-w-0 flex-col">
                      <span className="flex min-w-0 items-center gap-2"><span className="truncate font-semibold">{m.user.name}</span>{mine && <Badge>You</Badge>}</span>
                      {m.user.login && <span className="truncate text-s text-dim">@{m.user.login}</span>}
                    </span>
                  </span>
                </Td>
                <Td>
                  {mayChange ? (
                    <Menu label={`Role for ${m.user.name}`} groups={roleGroups} trigger={
                      <button type="button" disabled={busy === m.user.id} aria-label={`Role for ${m.user.name}: ${ROLE_WORD[shownRole(m)]}`} data-testid="member-role"
                        className={buttonClass("secondary", "h-7 gap-1.5 bg-transparent px-2 text-s")}>
                        {ROLE_WORD[shownRole(m)]}<Icon name="chevron-down" size={10} className="text-dim" />
                      </button>} />
                  ) : <span data-testid="member-role-fixed">{ROLE_WORD[shownRole(m)]}</span>}
                </Td>
                {showAgents && (
                  <Td data-testid="member-agents">
                    {m.agents?.length
                      ? <span className="flex items-center gap-1.5" role="list" aria-label={`Agents ${m.user.name} connected`}>{m.agents.map((h) => <span key={h} role="listitem" className="grid size-5 place-items-center"><HarnessLogo harness={h} size={16} title={harnessMark(h).name} /></span>)}</span>
                      : <span className="text-s text-dim">None connected</span>}
                  </Td>
                )}
                <Td className="tabular-nums text-dim">{owned(m.user.id)}</Td>
                <Td className="text-dim">{lastActive(m.last_active)}</Td>
                <Td right>
                  {(mine || mayChange) && <Menu label={`Actions for ${m.user.name}`} align="end" groups={rowGroups}
                    trigger={<IconButton label={`Actions for ${m.user.name}`} data-testid="member-actions"><Icon name="more" size={16} /></IconButton>} />}
                </Td>
              </tr>
            );
          })}
        </Table>
        <p className="m-0 text-s text-dim">A member runs their own projects. An admin also manages people, agents, usage and settings. An owner also manages owners and can delete the org.</p>
      </section>

      <section className="flex flex-col gap-2.5">
        <SectionHead note={invites.length ? `${invites.length} waiting` : undefined}>Invitations</SectionHead>
        <Table label={`Invitations to ${org.name}`} testid="invitations"
          head={[{ label: "Invited" }, { label: "Role" }, { label: "Invited by" }, { label: "State" }, { label: "Expires" }, { label: "Actions", hidden: true }]}
          empty={invites.length === 0 ? <EmptyState title="No invitations waiting" action={<Button onClick={() => setInviting(true)}>Invite people</Button>}>People you invite show here until they join.</EmptyState> : undefined}>
          {invites.map((i) => {
            const expired = i.state ? i.state === "expired" : Date.parse(i.expires_at) < Date.now();
            return (
              <tr key={i.id} data-testid="invitation">
                <Td grow><span className="block truncate">{invitee(i)}</span></Td>
                <Td>{ROLE_WORD[i.role]}</Td>
                <Td><span className="flex items-center gap-2"><PersonMark size={18} name={i.invited_by.name} login={i.invited_by.login} avatarUrl={i.invited_by.avatar_url} />{i.invited_by.name}</span></Td>
                <Td><StatePill state={expired ? "failed" : "queued"} label={expired ? "Expired" : "Invited"} /></Td>
                <Td className="text-dim">{expires(i.expires_at)}</Td>
                <Td right>
                  <span className="flex justify-end gap-1">
                    <Button kind="quiet" className="h-7 px-2 text-s" onClick={() => setAsk({ kind: "renew", invitation: i })} data-testid="invitation-renew" aria-label={`New link for ${invitee(i)}`}>New link</Button>
                    <Button kind="quiet" className="h-7 px-2 text-s" onClick={() => setAsk({ kind: "withdraw", invitation: i })} data-testid="invitation-withdraw" aria-label={`Withdraw the invitation for ${invitee(i)}`}>Withdraw</Button>
                  </span>
                </Td>
              </tr>
            );
          })}
        </Table>
      </section>

      <Dialog open={ask?.kind === "remove"} onOpenChange={() => setAsk(null)} danger testid="remove-member"
        title={`Remove ${askName} from ${org.name}?`} keep={`Keep ${askFirst}`} action={`Remove ${askFirst}`} running="Removing…"
        consequences={ask?.kind === "remove" ? [
          owned(ask.member.user.id) > 0 ? `Their ${owned(ask.member.user.id) === 1 ? "project stops" : `${owned(ask.member.user.id)} projects stop`} and nobody can open ${owned(ask.member.user.id) === 1 ? "it" : "them"}. Admins still see ${owned(ask.member.user.id) === 1 ? "it" : "them"} on Projects, kept until ${keptUntil()}.` : "They have no projects here.",
          "You can invite them again later.",
          "Their agent connections stay with their own account.",
        ] : undefined}
        onAction={async () => { if (ask?.kind !== "remove") return; await api.removeMember(org.id, ask.member.user.id); await load(); toast(`${ask.member.user.name} was removed from ${org.name}`); }}>
        {askFirst} loses access now.
      </Dialog>
      <Dialog open={ask?.kind === "leave"} onOpenChange={() => setAsk(null)} danger testid="leave-org"
        title={`Leave ${org.name}?`} keep="Stay" action={`Leave ${org.name}`} running="Leaving…"
        consequences={[owned(me) > 0 ? "Your projects here stop and you can no longer open them." : "You have no projects here.", "Your agent connections stay with your account."]}
        onAction={async () => { await api.removeMember(org.id, me); left?.(); }}>
        You lose access now. An admin has to invite you again to come back.
      </Dialog>
      <Dialog open={ask?.kind === "owner"} onOpenChange={() => setAsk(null)} testid="change-owner" danger={ask?.kind === "owner" && ask.to !== "owner"}
        title={ask?.kind === "owner" ? (ask.to === "owner" ? `Make ${askName} an owner of ${org.name}?` : `Make ${askName} ${aRole(ask.to)} instead of an owner?`) : ""}
        keep={ask?.kind === "owner" && ask.to === "owner" ? `Keep ${askFirst} as ${aRole(picked(ask.member))}` : `Keep ${askFirst} as an owner`}
        action={ask?.kind === "owner" ? `Make ${askFirst} ${aRole(ask.to)}` : ""} running="Saving…"
        onAction={async () => {
          if (ask?.kind !== "owner") return;
          if (ask.to === "owner") await api.setOwner(org.id, ask.member.user.id, true);
          else { await api.setOwner(org.id, ask.member.user.id, false); await api.setRole(org.id, ask.member.user.id, ask.to); }
          await load();
          toast(`${ask.member.user.name} is now ${aRole(ask.to)}`);
        }}>
        {ask?.kind === "owner" && ask.to === "owner"
          ? "Owners can make and remove other owners and delete the org, with everything in it."
          : `${askFirst} can no longer manage owners or delete the org.`}
      </Dialog>
      <Dialog open={ask?.kind === "withdraw"} onOpenChange={() => setAsk(null)} danger testid="withdraw-invitation"
        title={ask?.kind === "withdraw" ? `Withdraw the invitation${ask.invitation.login || ask.invitation.email ? ` for ${invitee(ask.invitation)}` : ""}?` : ""}
        keep="Keep it" action="Withdraw invitation" running="Withdrawing…"
        onAction={async () => { if (ask?.kind !== "withdraw") return; await api.revokeInvitation(org.id, ask.invitation.id); await load(); toast("Invitation withdrawn"); }}>
        Its link stops working at once.
      </Dialog>
      <Dialog open={ask?.kind === "renew"} onOpenChange={() => setAsk(null)} testid="renew-invitation"
        title={ask?.kind === "renew" ? `Make a new link${ask.invitation.login || ask.invitation.email ? ` for ${invitee(ask.invitation)}` : ""}?` : ""}
        keep="Keep the old link" action="Make a new link" running="Making it…"
        onAction={async () => {
          if (ask?.kind !== "renew") return;
          const fresh = await api.renewInvitation(org.id, ask.invitation.id);
          await load();
          // This dialog closes and hands focus back before the link is shown.
          setTimeout(() => setRenewed({ invitation: ask.invitation, fresh }), 0);
        }}>
        A link can't be shown again after it is made. The link you sent before stops working, and the new one lasts 7 days.
      </Dialog>
      <Dialog open={!!renewed} onOpenChange={(o) => { if (!o) setRenewed(null); }} form testid="renewed-link" title="Send this link" action="Done" onAction={() => {}}>
        {renewed && (
          <>
            <p className="m-0">It works once, for 7 days, and is shown only now. Quark Cloud doesn't send it for you.</p>
            <SecretBox>
              <div className="flex min-w-0 flex-col gap-2">
                <span id="renewed-invitee" className="p-0 font-sans text-control font-medium text-fg">{invitee(renewed.invitation)}</span>
                <CopyField label="Invitation link" value={invitationLink(location.origin, renewed.fresh.code)} max={52} testid="invite-link" describedBy="renewed-invitee" />
              </div>
            </SecretBox>
          </>
        )}
      </Dialog>
      <InviteDialog org={org} open={inviting} onOpenChange={setInviting} onInvited={() => void load()} />
    </div>
  );
}

/** When an invitation stops working: "Tomorrow", "Dec 20", "Today, 4:10 PM", and the day it lapsed once it has. */
export function expires(ts: string | null | undefined, now = Date.now()): string {
  const t = ts ? Date.parse(ts) : NaN;
  if (!isFinite(t)) return "Never";
  const d = new Date(t), n = new Date(now);
  if (d.toDateString() === n.toDateString()) return `Today, ${d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`;
  if (d.toDateString() === new Date(now + 86_400_000).toDateString()) return "Tomorrow";
  return d.toLocaleDateString(undefined, d.getFullYear() === n.getFullYear() ? { month: "short", day: "numeric" } : { month: "short", day: "numeric", year: "numeric" });
}

/** Invite people by GitHub username or email, or make one link anyone can use. The links are shown once, to copy: Quark Cloud sends no mail. */
function InviteDialog({ org, open, onOpenChange, onInvited }: { org: CloudOrg; open: boolean; onOpenChange: (open: boolean) => void; onInvited: () => void }) {
  const [who, setWho] = useState<string[]>([]);
  const [role, setRole] = useState<PickedRole>("member");
  const [made, setMade] = useState<NewInvitation[] | null>(null);
  useEffect(() => { if (open) { setWho([]); setRole("member"); setMade(null); } }, [open]);
  const logins = who.filter((t) => inviteeKind(t) === "github").map((t) => t.trim().replace(/^@/, ""));
  const emails = who.filter((t) => inviteeKind(t) === "email").map((t) => t.trim());
  const good = logins.length + emails.length;
  const bad = who.length - good;
  const send = async () => {
    const apiRole: OrgRole = role === "admin" || role === "owner" ? "admin" : "member";
    setMade(await api.invite(org.id, apiRole, logins, emails));
    onInvited();
    // The dialog stays open to hand over the links.
    return false;
  };
  if (made) {
    const named = made.some((m) => m.login), mailed = made.some((m) => m.email);
    return (
      <Dialog open={open} onOpenChange={onOpenChange} form testid="invite-links" title={made.length === 1 ? "Send this link" : `${made.length} links to send`}
        action="Done" onAction={() => {}}>
        <p className="m-0">
          Quark Cloud doesn't send these for you. Each link works once, for 7 days, and is shown only now; New link on Invitations makes another.
          {named && " A link for a GitHub username works only for that account."}{mailed && " A link for an email works for whoever opens it."}{!named && !mailed && " Anyone with this link can join."}
        </p>
        {made.map((m) => (
          <SecretBox key={m.id}>
            <div className="flex min-w-0 flex-col gap-2">
              <span id={`invitee-${m.id}`} className="p-0 font-sans text-control font-medium text-fg">{invitee(m)}</span>
              <CopyField label="Invitation link" value={invitationLink(location.origin, m.code)} max={52} testid="invite-link" describedBy={`invitee-${m.id}`} />
            </div>
          </SecretBox>
        ))}
      </Dialog>
    );
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange} form testid="invite" title={`Invite people to ${org.name}`} keep="Cancel" running="Inviting…" canAct={bad === 0 && good <= 50}
      action={good === 0 ? "Make an invitation link" : `Make ${good} ${good === 1 ? "invitation" : "invitations"}`}
      onAction={send}>
      <Field label="GitHub usernames or emails" group
        hint="Separate with a comma or a space. Each gets a link for you to send; they sign in with GitHub to join. Leave this empty to make one link anyone can use."
        error={bad > 0 ? `${bad === 1 ? "One entry is" : `${bad} entries are`} not a GitHub username or an email. Fix or remove ${bad === 1 ? "it" : "them"}.` : good > 50 ? "Invite at most 50 people at a time." : undefined}>
        <TokenInput label="GitHub usernames or emails" placeholder="@username, name@example.com" value={who} onChange={setWho} valid={(t) => inviteeKind(t) !== null} testid="invite-who" />
      </Field>
      <Field label="Role for these people" group>
        <RolePicker value={role} onChange={setRole} testid="invite-role" />
      </Field>
    </Dialog>
  );
}
