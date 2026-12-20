// Console: Your account (every role). The person, apart from any org: their profile, the agents
// and services connected as them, the devices they are signed in on, and the orgs they are in.
// Only they see it. It opens from the person's name at the foot of the nav.
import React, { useCallback, useEffect, useState } from "react";
import { Badge, Banner, Button, ButtonLink, Dialog, Icon, PersonMark, StatePill, useToast } from "../ui";
import { api, ApiError, currentSession, ownerId, type CloudOrg, type CloudUser, type Identity, type SignedIn } from "./api";
import { GitHubMark } from "./Connections";
import { Table, Td, PageHead, SectionHead, lastActive } from "./kit";
import { MyTrackers } from "./Trackers";
import { MyCloudAccounts } from "./CloudAccounts";
import { MyAgents } from "./MyAgents";
import { MySecrets } from "./Secrets";
import { MyTelemetry } from "./Telemetry";
import { ROLE_WORD, shownRole } from "./People";

/** The sections of the page, in order: the nav links to each. */
export const ACCOUNT_SECTIONS = [
  { id: "profile", label: "Profile" }, { id: "agents", label: "Your agents" }, { id: "connections", label: "Your connections" },
  { id: "secrets", label: "Your secrets" },
  { id: "devices", label: "Devices" }, { id: "orgs", label: "Orgs" }, { id: "telemetry", label: "Telemetry" },
] as const;

/** A device as sign-in recorded it, in words. */
export function deviceWord(d: string): string {
  if (d === "web" || d === "browser") return "Browser";
  if (d === "unknown device" || !d) return "A device";
  return d;
}

const stamp = (iso: string) => {
  const t = new Date(iso);
  return Number.isNaN(t.getTime()) ? "—" : t.toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
};

type Ask = { kind: "device"; session: SignedIn } | { kind: "others" } | { kind: "leave"; org: CloudOrg };

export function Account({ user, orgs, open, changed, createOrg }: {
  user: CloudUser & { email?: string | null };
  orgs: CloudOrg[];
  /** Opens an org in the console. */
  open: (org: string) => void;
  /** The person's orgs changed (they left one). */
  changed: () => void;
  createOrg: () => void;
}) {
  const toast = useToast();
  const [ids, setIds] = useState<Identity[] | null>(null);
  const [sessions, setSessions] = useState<SignedIn[] | null>(null);
  const [mine, setMine] = useState<Record<string, number>>({});
  const [err, setErr] = useState<string | null>(null);
  const [ask, setAsk] = useState<Ask | null>(null);
  const fail = (e: unknown) => setErr(e instanceof Error ? e.message : String(e));
  const load = useCallback(() => {
    api.identities().then(setIds).catch(fail);
    api.sessions().then(setSessions).catch(fail);
  }, []);
  useEffect(load, [load]);
  useEffect(() => {
    let live = true;
    void Promise.all(orgs.map((o) => api.projects(o.id).then((ps) => [o.id, ps.filter((p) => ownerId(p) === user.id).length] as const).catch(() => null)))
      .then((all) => { if (live) setMine(Object.fromEntries(all.filter((x): x is readonly [string, number] => !!x))); });
    return () => { live = false; };
  }, [orgs, user.id]);

  const here = currentSession();
  const others = (sessions ?? []).filter((s) => s.id !== here);
  const github = ids?.find((i) => i.provider === "github");
  const askOrg = ask?.kind === "leave" ? ask.org : null;

  return (
    <div className="flex w-full max-w-[880px] flex-col gap-7" data-testid="account">
      <PageHead title="Your account" sub="Your profile, agents, devices and orgs. Only you see this." />
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}

      <section id="profile" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-profile">
        <SectionHead id="acc-profile">Profile</SectionHead>
        <div className="flex flex-wrap items-center gap-4 rounded-l border border-line bg-surface-1 px-4 py-3.5" data-testid="profile">
          <PersonMark size={40} name={user.name} login={user.login} avatarUrl={user.avatar_url} />
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="text-m font-semibold wrap-anywhere">{user.name}</span>
            <span className="text-dim wrap-anywhere">{[user.login && `@${user.login}`, user.email].filter(Boolean).join(" · ")}</span>
            <span className="text-s text-dim">Your name and picture come from GitHub each time you sign in.</span>
          </div>
          <ButtonLink href="https://github.com/settings/profile" target="_blank" rel="noreferrer">Edit on GitHub<Icon name="open" size={12} /></ButtonLink>
        </div>
      </section>

      <section id="agents" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-agents">
        <SectionHead id="acc-agents" note="Connect once. Every project you run uses them.">Your agents</SectionHead>
        <MyAgents />
      </section>

      <section id="connections" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-connections">
        <SectionHead id="acc-connections" note="Services agents use as you.">Your connections</SectionHead>
        <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid="my-connections">
          <div className="flex min-h-[60px] flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5">
            <span className="grid size-7 flex-none place-items-center"><GitHubMark /></span>
            <div className="flex min-w-[200px] flex-1 flex-col">
              <span className="font-semibold">GitHub</span>
              <span className="text-s text-dim">{github?.login ?? user.login ? `Connected as @${github?.login ?? user.login} · commits and pull requests carry your name` : "You sign in to Quark Cloud with it"}</span>
            </div>
            <StatePill state="done" label="Connected" />
          </div>
          <MyTrackers />
          <MyCloudAccounts />
        </div>
      </section>

      <MySecrets user={user} orgs={orgs} />

      <section id="devices" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-devices">
        <SectionHead id="acc-devices" note="Where you are signed in to Quark Cloud."
          right={others.length > 0 ? <Button className="h-7 px-2.5 text-s" onClick={() => setAsk({ kind: "others" })} data-testid="sign-out-others">Sign out everywhere else</Button> : undefined}>Devices</SectionHead>
        <Table label="Devices you are signed in on" testid="sessions" head={[{ label: "Device" }, { label: "Signed in" }, { label: "Last active" }, { label: "Actions", hidden: true }]}>
          {(sessions ?? []).map((s) => (
            <tr key={s.id} data-testid="session">
              <Td grow><span className="flex items-center gap-2"><span className="truncate font-medium">{deviceWord(s.device)}</span>{s.id === here && <Badge>This device</Badge>}</span></Td>
              <Td className="text-dim">{stamp(s.since)}</Td>
              <Td className="text-dim">{s.id === here ? "Now" : lastActive(s.last)}</Td>
              <Td right><Button kind="quiet" className="h-7 px-2 text-s" onClick={() => setAsk({ kind: "device", session: s })} aria-label={`Sign out of ${deviceWord(s.device)}${s.id === here ? ", this device" : ""}`}>Sign out</Button></Td>
            </tr>
          ))}
        </Table>
        <p className="m-0 text-s text-dim">A device you sign out stops within a few minutes.</p>
      </section>

      <section id="orgs" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-orgs">
        <SectionHead id="acc-orgs" count={orgs.length} right={<Button className="h-7 px-2.5 text-s" onClick={createOrg} data-testid="account-create-org">Create an org</Button>}>Orgs</SectionHead>
        <Table label="Your orgs" testid="my-orgs" head={[{ label: "Org" }, { label: "Your role" }, { label: "Your projects" }, { label: "Actions", hidden: true }]}>
          {orgs.map((o) => (
            <tr key={o.id} data-testid="my-org">
              <Td grow><span className="block truncate font-semibold">{o.name}</span></Td>
              <Td>{ROLE_WORD[shownRole(o)]}</Td>
              <Td className="tabular-nums text-dim">{mine[o.id] ?? "—"}</Td>
              <Td right>
                <span className="flex justify-end gap-1">
                  <Button kind="quiet" className="h-7 px-2 text-s" onClick={() => open(o.id)} aria-label={`Open ${o.name}`}>Open</Button>
                  <Button kind="quiet" className="h-7 px-2 text-s" onClick={() => setAsk({ kind: "leave", org: o })} aria-label={`Leave ${o.name}`} data-testid="leave-org-open">Leave…</Button>
                </span>
              </Td>
            </tr>
          ))}
        </Table>
      </section>

      <MyTelemetry orgs={orgs} />

      <Dialog open={ask?.kind === "device"} onOpenChange={() => setAsk(null)} testid="sign-out-device"
        title={ask?.kind === "device" ? (ask.session.id === here ? "Sign out of Quark Cloud on this device?" : `Sign out of ${deviceWord(ask.session.device)}?`) : ""}
        keep="Stay signed in" action="Sign out" running="Signing out…"
        onAction={async () => {
          if (ask?.kind !== "device") return;
          await api.endSession(ask.session.id);
          if (ask.session.id === here) { location.assign("/"); return; }
          load(); toast(`Signed out of ${deviceWord(ask.session.device)}`);
        }}>
        {ask?.kind === "device" && ask.session.id === here ? "You sign in again with GitHub. Work in your projects carries on." : "It stops within a few minutes. Work in your projects carries on."}
      </Dialog>
      <Dialog open={ask?.kind === "others"} onOpenChange={() => setAsk(null)} testid="sign-out-others-dialog"
        title={`Sign out of ${others.length === 1 ? "1 other device" : `${others.length} other devices`}?`} keep="Keep them signed in" action="Sign out everywhere else" running="Signing out…"
        onAction={async () => { await Promise.all(others.map((s) => api.endSession(s.id))); load(); toast("Signed out everywhere else"); }}>
        This device stays signed in. The others stop within a few minutes.
      </Dialog>
      <Dialog open={!!askOrg} onOpenChange={() => setAsk(null)} danger testid="account-leave-org"
        title={`Leave ${askOrg?.name ?? ""}?`} keep="Stay" action={`Leave ${askOrg?.name ?? ""}`} running="Leaving…"
        consequences={askOrg ? [(mine[askOrg.id] ?? 0) > 0 ? `Your ${mine[askOrg.id] === 1 ? "project there stops" : `${mine[askOrg.id]} projects there stop`} and you can no longer open ${mine[askOrg.id] === 1 ? "it" : "them"}.` : "You have no projects there.", "Your agent connections stay with your account."] : undefined}
        onAction={async () => {
          if (!askOrg) return;
          try { await api.removeMember(askOrg.id, user.id); } catch (e) {
            if (e instanceof ApiError && e.code === "last_owner") throw new Error(`You are the last owner of ${askOrg.name}. Make someone else an owner on People first, or delete the org in Org settings.`);
            throw e;
          }
          changed(); toast(`You left ${askOrg.name}`);
        }}>
        You lose access now. An admin has to invite you again to come back.
      </Dialog>
    </div>
  );
}
