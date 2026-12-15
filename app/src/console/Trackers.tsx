// Jira and Linear, in the same three layers as agents. The org turns a tracker on with its Jira
// site or Linear workspace (Connections, admins); each person connects their own account once
// (Your account), so agents read and update issues as them; a project picks its tracker in its own
// settings. For now a person connects by pasting an API token or key, which Quark Cloud checks
// with the tracker before it keeps it.
import React, { useCallback, useEffect, useState } from "react";
import { Button, Dialog, Drawer, Field, Icon, IconButton, Menu, PersonMark, SecretField, StatePill, TextInput, useToast } from "../ui";
import { api, ApiError, type CloudOrg, type MyTracker, type OrgTracker, type TrackerKind } from "./api";
import { connectedLine } from "./Agents";

/** What each tracker is called, and what its org and its people give Quark. */
export const TRACKERS: Record<TrackerKind, {
  name: string; vendor: string; place: string; placeholder: string; hint: string;
  /** What a person pastes, and where they make one. */
  secret: string; secretUrl: string; email: boolean;
}> = {
  jira: {
    name: "Jira", vendor: "Atlassian", place: "Jira site", placeholder: "acme.atlassian.net", hint: "Your Jira Cloud site: its name, or its address ending in .atlassian.net.",
    secret: "API token", secretUrl: "https://id.atlassian.com/manage-profile/security/api-tokens", email: true,
  },
  linear: {
    name: "Linear", vendor: "Linear", place: "Linear workspace", placeholder: "acme", hint: "The name in your workspace's address: linear.app/acme.",
    secret: "API key", secretUrl: "https://linear.app/settings/account/security", email: false,
  },
};
export const TRACKER_KINDS = Object.keys(TRACKERS) as TrackerKind[];

/** The vendor's own mark (Simple Icons, CC0), in its brand colour. */
export function TrackerMark({ kind, size = 22 }: { kind: TrackerKind; size?: number }) {
  return kind === "jira" ? (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" className="flex-none text-[#2684ff]"><path fill="currentColor" d="M11.571 11.513H0a5.218 5.218 0 0 0 5.232 5.215h2.13v2.057A5.215 5.215 0 0 0 12.575 24V12.518a1.005 1.005 0 0 0-1.005-1.005zm5.723-5.756H5.736a5.215 5.215 0 0 0 5.215 5.214h2.129v2.058a5.218 5.218 0 0 0 5.215 5.214V6.758a1.001 1.001 0 0 0-1.001-1.001zM23.013 0H11.455a5.215 5.215 0 0 0 5.215 5.215h2.129v2.057A5.215 5.215 0 0 0 24 12.483V1.005A1.001 1.001 0 0 0 23.013 0Z" /></svg>
  ) : (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" className="flex-none text-[#7a85e8]"><path fill="currentColor" d="M2.886 4.18A11.982 11.982 0 0 1 11.99 0C18.624 0 24 5.376 24 12.009c0 3.64-1.62 6.903-4.18 9.105L2.887 4.18ZM1.817 5.626l16.556 16.556c-.524.33-1.075.62-1.65.866L.951 7.277c.247-.575.537-1.126.866-1.65ZM.322 9.163l14.515 14.515c-.71.172-1.443.282-2.195.322L0 11.358a12 12 0 0 1 .322-2.195Zm-.17 4.862 9.823 9.824a12.02 12.02 0 0 1-9.824-9.824Z" /></svg>
  );
}

/** Where a tracker lives: the Jira site or the Linear workspace's address. */
export function trackerPlace(t: { kind: TrackerKind; site?: string | null; workspace?: string | null }): string | null {
  if (t.kind === "jira") return t.site || null;
  return t.workspace ? `linear.app/${t.workspace}` : null;
}

/** One line on the org's tracker: "acme.atlassian.net · 3 of 5 people connected", or what turning it on does. */
export function orgTrackerLine(t: OrgTracker): string {
  const m = TRACKERS[t.kind];
  if (!t.on) return `Off. Turn it on with your ${m.place} so people can connect their own ${m.name} accounts.`;
  return [trackerPlace(t), typeof t.connected === "number" ? connectedLine(t.connected, t.members ?? null) : null].filter(Boolean).join(" · ");
}

/** Why Quark Cloud refused a site or workspace, in words for beside the field. */
export function placeRefusal(kind: TrackerKind, typed: string, e: unknown): string {
  const m = TRACKERS[kind];
  const code = e instanceof ApiError ? e.code : null;
  if (code === "site_not_found") return `Quark couldn't find a ${m.place} at ${typed.trim()}. Check the name and try again.`;
  if (code === "check_failed") return `${m.name} couldn't be reached to check it. Try again in a minute.`;
  if (e instanceof ApiError && e.status === 400) return kind === "jira" ? "A Jira site is a name, or an address ending in .atlassian.net." : "A Linear workspace is the name in its address, such as acme.";
  return e instanceof Error ? e.message : String(e);
}

/** Why a person's token or key was refused. */
export function tokenRefusal(kind: TrackerKind, e: unknown): string {
  const m = TRACKERS[kind];
  const code = e instanceof ApiError ? e.code : null;
  if (code === "refused") return `${m.name} didn't accept this ${m.secret}${m.email ? " for that email" : ""}. It may have expired or been copied in part. Make a new one and paste it.`;
  if (code === "check_failed") return `${m.name} couldn't be reached to check it. Try again in a minute.`;
  if (code === "tracker_off") return `Your org hasn't turned ${m.name} on, so it can't be connected.`;
  return e instanceof Error ? e.message : String(e);
}

const day = (ts?: string | null) => (ts ? new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" }) : null);
const rowClass = "flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5";

function Row({ kind, status, children, testid }: { kind: TrackerKind; status: React.ReactNode; children?: React.ReactNode; testid: string }) {
  return (
    <div data-testid={testid} className={rowClass}>
      <span className="grid size-7 flex-none place-items-center"><TrackerMark kind={kind} /></span>
      <div className="flex min-w-[200px] flex-1 flex-col">
        <span className="truncate font-semibold">{TRACKERS[kind].name}</span>
        <span className="text-s text-dim wrap-anywhere">{status}</span>
      </div>
      <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">{children}</div>
    </div>
  );
}

/**
 * The org's Jira and Linear rows, for the Connections page's issue trackers. Renders nothing on a
 * Quark Cloud that doesn't offer trackers yet.
 */
export function OrgTrackers({ org }: { org: CloudOrg }) {
  const toast = useToast();
  const [trackers, setTrackers] = useState<OrgTracker[] | null>(null);
  const [setting, setSetting] = useState<OrgTracker | null>(null);
  const [turningOff, setTurningOff] = useState<OrgTracker | null>(null);
  const [who, setWho] = useState<TrackerKind | null>(null);
  const [typed, setTyped] = useState("");
  const [refused, setRefused] = useState<string | null>(null);
  const load = useCallback(async () => {
    try { setTrackers(await api.trackers(org.id)); } catch { setTrackers((now) => now ?? []); }
  }, [org.id]);
  useEffect(() => { void load(); }, [load]);

  const rows = TRACKER_KINDS.map((k) => trackers?.find((t) => t.kind === k)).filter((t): t is OrgTracker => !!t);
  if (rows.length === 0) return null;
  const seen = rows.find((t) => t.kind === who) ?? null;
  const ask = (t: OrgTracker) => { setTyped((t.kind === "jira" ? t.site : t.workspace) ?? ""); setRefused(null); setSetting(t); };
  const sm = setting ? TRACKERS[setting.kind] : null;

  return (
    <>
      {rows.map((t) => {
        const m = TRACKERS[t.kind];
        const place = trackerPlace(t);
        return (
          <Row key={t.kind} kind={t.kind} testid={`tracker-${t.kind}`}
            status={t.on && t.people && typeof t.connected === "number"
              ? <>{place} · <button type="button" data-testid={`tracker-who-${t.kind}`} onClick={() => setWho(t.kind)}
                  className="cursor-pointer rounded-s border-0 bg-transparent p-0 font-sans text-s text-link hover:underline hover:underline-offset-3 focus-visible:outline-2 focus-visible:outline-accent">{connectedLine(t.connected, t.members ?? null)}</button></>
              : orgTrackerLine(t)}>
            {t.on ? (
              <>
                <StatePill state="done" label="On" />
                <Menu label={`More for ${m.name}`} align="end" groups={[
                  { actions: [{ label: `Change the ${m.place}…`, onSelect: () => setTimeout(() => ask(t), 0) }] },
                  { actions: [{ label: `Turn off ${m.name}…`, danger: true, testid: `tracker-off-${t.kind}`, onSelect: () => setTimeout(() => setTurningOff(t), 0) }] },
                ]} trigger={<IconButton label={`More for ${m.name}`} data-testid={`tracker-more-${t.kind}`}><Icon name="more" size={16} /></IconButton>} />
              </>
            ) : <Button onClick={() => ask(t)} data-testid={`tracker-on-${t.kind}`}>Turn on…</Button>}
          </Row>
        );
      })}

      <Dialog open={!!setting} onOpenChange={(o) => { if (!o) setSetting(null); }} form testid="tracker-set"
        title={setting && sm ? (setting.on ? `Change the ${sm.place}?` : `Turn on ${sm.name} for ${org.name}?`) : ""}
        keep={setting?.on ? "Keep it as it is" : `Keep ${sm?.name ?? ""} off`} action={setting?.on ? `Change the ${sm?.place ?? ""}` : `Turn on ${sm?.name ?? ""}`}
        running={`Checking with ${sm?.name ?? ""}…`} canAct={typed.trim().length > 0}
        onAction={async () => {
          if (!setting || !sm) return;
          try { await api.setTracker(org.id, setting.kind, typed.trim()); } catch (e) { setRefused(placeRefusal(setting.kind, typed, e)); return false; }
          await load(); toast(setting.on ? `${sm.place} changed` : `${sm.name} is on for ${org.name}`);
        }}>
        {setting && sm && (
          <>
            <p className="m-0 text-dim">{setting.on
              ? `Projects and people's ${sm.name} connections move to the new one. A connection that has no access there stops working until its owner connects again.`
              : `People in ${org.name} then connect their own ${sm.name} accounts, and each project can pick ${sm.name} for its issues. Agents read and update issues as the person whose project it is.`}</p>
            <Field label={sm.place} hint={sm.hint} error={refused ?? undefined}>
              <TextInput value={typed} mono placeholder={sm.placeholder} invalid={!!refused} spellCheck={false} autoCapitalize="off"
                onChange={(e) => { setTyped(e.target.value); setRefused(null); }} data-testid="tracker-place" />
            </Field>
          </>
        )}
      </Dialog>

      <Dialog open={!!turningOff} onOpenChange={(o) => { if (!o) setTurningOff(null); }} danger testid="tracker-off"
        title={turningOff ? `Turn off ${TRACKERS[turningOff.kind].name} for ${org.name}?` : ""}
        keep={`Keep ${turningOff ? TRACKERS[turningOff.kind].name : ""} on`} action={`Turn off ${turningOff ? TRACKERS[turningOff.kind].name : ""}`} running="Turning off…"
        consequences={turningOff ? [
          `Agents in projects that use ${TRACKERS[turningOff.kind].name} can no longer read or update issues.`,
          `People's ${TRACKERS[turningOff.kind].name} connections are kept, unused. Turning it back on restores them.`,
          `Nothing changes in ${TRACKERS[turningOff.kind].name} itself.`,
        ] : undefined}
        onAction={async () => { if (!turningOff) return; await api.removeTracker(org.id, turningOff.kind); await load(); toast(`${TRACKERS[turningOff.kind].name} is off for ${org.name}`); }}>
        {turningOff && typeof turningOff.connected === "number" && turningOff.connected > 0 && <>{turningOff.connected} {turningOff.connected === 1 ? "person has" : "people have"} {TRACKERS[turningOff.kind].name} connected.</>}
      </Dialog>

      <Drawer open={!!seen} onOpenChange={(o) => { if (!o) setWho(null); }} kicker="Issue tracker" title={seen ? TRACKERS[seen.kind].name : ""} testid="tracker-who">
        {seen && (
          <div className="flex flex-col gap-3">
            <span className="text-dim">{connectedLine(seen.connected ?? 0, seen.members ?? null)}</span>
            {seen.people?.length ? (
              <ul className="m-0 flex list-none flex-col p-0 [&>*+*]:border-t [&>*+*]:border-line">
                {[...seen.people].sort((a, b) => a.user.name.localeCompare(b.user.name)).map((x) => (
                  <li key={x.user.id} className="flex min-w-0 items-center gap-2.5 py-2" data-testid="tracker-person">
                    <PersonMark name={x.user.name} login={x.user.login} avatarUrl={x.user.avatar_url} />
                    <span className="min-w-0 flex-1 truncate font-medium">{x.user.name}</span>
                    <span className="flex-none text-s text-dim">{day(x.connected_at) ? `Since ${day(x.connected_at)}` : "Connected"}</span>
                  </li>
                ))}
              </ul>
            ) : <span>Nobody has connected their {TRACKERS[seen.kind].name} account yet. Each person does that in Your account.</span>}
          </div>
        )}
      </Drawer>
    </>
  );
}

/** One line on a person's tracker: how it is connected, or what connecting gives. */
export function myTrackerLine(kind: TrackerKind, saved: MyTracker | undefined): string {
  const m = TRACKERS[kind];
  if (!saved) return `Connect your own ${m.name} account, so agents read and update issues as you`;
  const places = [...new Set((saved.orgs ?? []).map((o) => trackerPlace({ kind, ...o })).filter(Boolean))];
  return [`Connected${saved.email ? ` as ${saved.email}` : ""}`, places.join(", "), day(saved.since) && `since ${day(saved.since)}`].filter(Boolean).join(" · ");
}

/**
 * A person's Jira and Linear rows, for Your connections: the trackers their orgs turned on, and
 * any they connected before. Renders nothing where there are none.
 */
export function MyTrackers() {
  const toast = useToast();
  const [mine, setMine] = useState<{ trackers: MyTracker[]; available: TrackerKind[]; ready: boolean } | null>(null);
  const [connecting, setConnecting] = useState<TrackerKind | null>(null);
  const [leaving, setLeaving] = useState<TrackerKind | null>(null);
  const load = useCallback(async () => {
    try { setMine(await api.myTrackers()); } catch { /* A Quark Cloud without trackers: no rows. */ }
  }, []);
  useEffect(() => { void load(); }, [load]);
  if (!mine?.ready) return null;
  const saved = (k: TrackerKind) => mine.trackers.find((t) => t.kind === k);
  const rows = TRACKER_KINDS.filter((k) => mine.available.includes(k) || saved(k));

  return (
    <>
      {rows.map((k) => {
        const s = saved(k);
        const m = TRACKERS[k];
        return (
          <Row key={k} kind={k} testid={`my-tracker-${k}`} status={myTrackerLine(k, s)}>
            {s ? (
              <>
                <StatePill state="done" label="Connected" />
                <Button kind="quiet" onClick={() => setLeaving(k)} aria-label={`Disconnect ${m.name}`}>Disconnect</Button>
              </>
            ) : <Button onClick={() => setConnecting(k)} aria-label={`Connect ${m.name}`} data-testid={`my-tracker-connect-${k}`}>Connect</Button>}
          </Row>
        );
      })}
      {connecting && <ConnectTracker kind={connecting} onClose={() => setConnecting(null)} connected={async () => { await load(); toast(`${TRACKERS[connecting].name} is connected`); }} />}
      <Dialog open={!!leaving} onOpenChange={(o) => { if (!o) setLeaving(null); }} danger testid="disconnect-tracker"
        title={`Disconnect ${leaving ? TRACKERS[leaving].name : ""}?`} keep="Keep it connected" action={`Disconnect ${leaving ? TRACKERS[leaving].name : ""}`} running="Disconnecting…"
        consequences={leaving ? [`Agents in your projects can no longer read or update ${TRACKERS[leaving].name} issues.`, `Quark deletes the stored ${TRACKERS[leaving].secret}.`, `Nothing changes in ${TRACKERS[leaving].name} itself.`] : undefined}
        onAction={async () => { if (!leaving) return; await api.removeMyTracker(leaving); await load(); toast(`${TRACKERS[leaving].name} is disconnected`); }} />
    </>
  );
}

/** Connect one tracker: the email for Jira, then the token or key, checked with the tracker before it is kept. */
function ConnectTracker({ kind, onClose, connected }: { kind: TrackerKind; onClose: () => void; connected: () => Promise<void> }) {
  const m = TRACKERS[kind];
  const [email, setEmail] = useState("");
  const [secret, setSecret] = useState("");
  const [state, setState] = useState<"idle" | "checking" | "error">("idle");
  const [refused, setRefused] = useState<string | null>(null);
  const clear = () => { if (state === "error") { setState("idle"); setRefused(null); } };
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="connect-tracker" title={`Connect ${m.name}`} keep="Cancel"
      action={state === "error" ? "Try again" : `Connect ${m.name}`} running={`Checking with ${m.name}…`}
      canAct={secret.trim().length > 0 && (!m.email || /^\S+@\S+$/.test(email.trim()))}
      onAction={async () => {
        setState("checking"); setRefused(null);
        try { await api.setMyTracker(kind, m.email ? { email: email.trim(), token: secret.trim() } : { token: secret.trim() }); }
        catch (e) { setRefused(tokenRefusal(kind, e)); setState("error"); return false; }
        await connected();
      }}>
      <p className="m-0 text-dim">Agents in your projects read and update {m.name} issues as you. Your {m.secret} is stored sealed, and only your projects can use it.</p>
      {m.email && (
        <Field label={`Your ${m.vendor} account email`}>
          <TextInput type="email" value={email} autoComplete="email" placeholder="you@example.com" onChange={(e) => { setEmail(e.target.value); clear(); }} data-testid="tracker-email" />
        </Field>
      )}
      <div className="flex flex-col gap-1.5">
        <span className="font-medium">Your {m.name} {m.secret}</span>
        <SecretField label={`Your ${m.name} ${m.secret}`} value={secret} onChange={(v) => { setSecret(v); clear(); }} state={state} error={refused} testid="tracker-secret" />
        <a href={m.secretUrl} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 self-start text-s text-link hover:underline hover:underline-offset-3">Make one in {m.name}<Icon name="open" size={12} /></a>
      </div>
    </Dialog>
  );
}
