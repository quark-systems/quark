// Connections: every Quark this app can show. The list says where each one is and how it is; one
// opens beside it to rename, move, check, sign in or out, or remove. Adding or signing in never
// moves the window: it says what was added and offers to switch.
import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  addAddress, addressId, canOpenWindows, canSwitch, changeAddress, checkConnection, type Connection, type ConnectionCheck, forgetConnection,
  launchChoice, listConnections, parseAddress, rememberClusters, renameConnection, reportConnectionState, setLaunchChoice, switchTo,
} from "../connections";
import { connectionId } from "../api/client";
import { openExternal } from "../links";
import { go, href } from "../nav";
import {
  cloudMe, dataPlanes, deviceApprove, deviceLookup, endPairing, lastControl, linkGitHub, orgGitHub, remoteAvailable, signOut, type OrgGitHub,
  type RemoteDataPlane,
} from "../remote";
import { sameCloud, useSignIn } from "../shell/cloudSignIn";
import { CodeField, CodeForm, isWholeCode, signInWithCode } from "../shell/EnterCode";
import { connectionIcon, openWindow, showConnection } from "../shell/ConnectionSwitcher";
import { type ShownConnection, useConnections } from "../shell/connectionStatus";
import { setDeviceCode, setPairLink, useDeviceCode, usePairLink } from "../shell/deviceCode";
import { start, useCapabilities, useStore } from "../store";
import {
  Banner, Button, ButtonLink, cx, Dialog, EmptyState, Field, FieldError, FieldHint, Fit, Icon, IconButton, OptionCards, ProjectLabel, Select,
  SettingGroup, SettingRow, StateShape, TextInput, type PillState,
} from "../ui";
import { errText } from "../util";
import { SignedInDevices } from "./SignedInDevices";

const LINE = "m-0 leading-normal text-dim wrap-anywhere [&_b]:font-medium [&_b]:text-fg";
const SECTION = "flex min-w-0 flex-col gap-2.5 border-t border-line pt-4";
const TITLE = "m-0 font-sans text-control font-semibold text-fg";

const host = (url: string) => url.replace(/^https?:\/\//, "");
const where = (c: Connection) => host(c.kind === "cloud" ? c.control ?? c.address : c.address);

export function Connections({ id }: { id?: string }) {
  const { list, current } = useConnections();
  const code = useDeviceCode();
  const pairing = useCapabilities().pairing;
  const adding = id === "add";
  const open = adding ? undefined : list.find((x) => x.c.id === id);
  const close = () => go({ name: "connections" });
  const [removing, setRemoving] = useState<ShownConnection | null>(null);

  if (!canSwitch()) {
    return (
      <>
        <div className="header"><h1>Connections</h1></div>
        <div className="screen scroll">
          <EmptyState title="This page shows one Quark">Use the Quark app to keep several connections and switch between them.</EmptyState>
          {pairing && <div className="mx-auto w-full max-w-[480px] p-6"><SignedInDevices /></div>}
        </div>
      </>
    );
  }
  const groups: [string, string, ShownConnection[]][] = [
    ["This computer", "The Quark installed here", list.filter((x) => x.c.id === "local")],
    ["Quark Cloud", "Your team's Quark", list.filter((x) => x.c.kind === "cloud")],
    ["Other addresses", "A Quark you run yourself", list.filter((x) => x.c.id !== "local" && x.c.kind !== "cloud")],
  ];
  return (
    <>
      <div className="header">
        <h1>Connections</h1>
        <span className="spacer" />
        <Button kind="primary" onClick={() => go({ name: "connections", id: "add" })} data-testid="connections-add"><Icon name="plus" size={14} />Add connection</Button>
      </div>
      <div className="screen flex min-w-0 font-sans text-control" data-testid="connections">
        <div className="min-w-0 flex-1 overflow-y-auto">
          <div className="mx-auto flex w-full max-w-[780px] flex-col gap-6 p-6">
            <p className={LINE}>Where Quark runs, and which one this window shows.</p>
            {groups.map(([title, question, shown]) => shown.length > 0 && (
              <SettingGroup key={title} title={title} question={question}>
                {shown.map((x) => <ConnectionRow key={x.c.id} x={x} open={open?.c.id === x.c.id} narrow={!!open} onRemove={() => setRemoving(x)} />)}
              </SettingGroup>
            ))}
            {current.c.kind !== "cloud" && list.some((x) => x.c.kind === "cloud" && x.c.state?.signed_in !== false) && <MoveOffer />}
            {remoteAvailable() && <LaunchChoice list={list} />}
          </div>
        </div>
        {open && <Details key={open.c.id} x={open} onClose={close} onRemove={() => setRemoving(open)} />}
      </div>
      {removing && (
        <Dialog open onOpenChange={(o) => { if (!o) setRemoving(null); }} danger testid="remove-connection" person
          title={`Remove ${removing.c.name} from this computer?`} keep="Keep it" action="Remove from this computer" running="Removing…"
          onAction={async () => { await remove(removing.c, removing.current); if (open?.c.id === removing.c.id) close(); }}>
          Its projects stay where they are, and you can add it again.
        </Dialog>
      )}
      <AddDialog open={adding} onClose={close} showing={current.c.name} />
      {code && <ApproveDevice key={code.code} control={code.control} initial={code.code} onClose={() => setDeviceCode(null)} />}
    </>
  );
}

function ConnectionRow({ x: { c, status, current }, open, narrow, onRemove }: { x: ShownConnection; open: boolean; narrow: boolean; onRemove: () => void }) {
  return (
    <div className={cx("flex min-w-0 items-center gap-2 pr-3", open && "bg-selection")} data-testid={`connections-row-${c.id}`}>
      <a href={href({ name: "connections", id: c.id })} aria-current={open || undefined} data-person-text="1"
        className="flex min-h-15 min-w-0 flex-1 items-center gap-3 rounded-m px-4 py-2 text-fg no-underline hover:bg-selection focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent">
        <span className="text-dim"><Icon name={connectionIcon(c)} /></span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <Fit className="font-semibold">{c.name}</Fit>
          <Fit className="font-mono text-s text-faint">{where(c)}</Fit>
        </span>
        <span className={cx("flex min-w-0 shrink-0 items-center gap-1.5 text-s text-dim", narrow ? "w-28" : "w-36")}>
          <span className={`ui-dot ${status.tone}`} aria-hidden="true" /><Fit>{status.word}</Fit>
        </span>
      </a>
      {current && c.kind !== "cloud" && status.word === "Signed out"
        ? <span className="flex w-28 shrink-0 justify-center"><Button aria-label={`Sign in to ${c.name}`} onClick={() => go({ name: "connections", id: c.id })}>Sign in</Button></span>
        : current ? <span className="w-28 shrink-0 text-center text-s text-dim" data-testid="connections-current">In this window</span>
        : <span className="flex w-28 shrink-0 justify-center"><Button aria-label={`Switch to ${c.name}`} onClick={() => stayAndSwitch(c)}>Switch</Button></span>}
      {canOpenWindows() && <IconButton label={`Open ${c.name} in a new window`} onClick={() => openWindow(c)}><Icon name="window" /></IconButton>}
      {c.id === "local" ? <span className="size-[30px] shrink-0" aria-hidden="true" />
        : <IconButton label={`Remove ${c.name}`} data-testid={`connections-remove-${c.id}`} onClick={onRemove}><Icon name="trash" /></IconButton>}
    </div>
  );
}

/** Moves the window to `c` and stays on this screen, where the row then says so. */
function stayAndSwitch(c: Connection) {
  switchTo(c, true);
  void start();
}

// ---- one connection ----------------------------------------------------------

function Details({ x, onClose, onRemove }: { x: ShownConnection; onClose: () => void; onRemove: () => void }) {
  const { c, current } = x;
  const pairing = useCapabilities().pairing;
  return (
    <aside aria-label={`${c.name} details`} data-testid="connection-details"
      className="box-border flex w-[380px] max-w-[50%] shrink-0 flex-col gap-4 overflow-y-auto border-l border-line bg-surface-1 px-4.5 py-4">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="text-dim"><Icon name={connectionIcon(c)} /></span>
        <h2 className="m-0 min-w-0 flex-1 font-sans text-[15px] font-semibold text-fg wrap-anywhere">{c.name}</h2>
        <IconButton label="Close" onClick={onClose}><Icon name="close" size={14} /></IconButton>
      </div>
      <EditForm c={c} current={current} />
      <Status x={x} />
      {c.kind === "cloud" && c.control && remoteAvailable() && <CloudSection c={c} control={c.control} />}
      {current && c.kind !== "cloud" && pairing && <SignedInDevices key={c.id} />}
      <div className={SECTION}>
        <div className="flex flex-wrap gap-2">
          {!current && <Button data-testid="connection-switch" onClick={() => showConnection(c)}>Switch to it</Button>}
          {c.id !== "local" && <Button kind="danger" data-testid="connection-remove" onClick={onRemove}>Remove…</Button>}
        </div>
        {c.id === "local" && <p className={LINE}>Always here. It needs no sign-in and can't be removed.</p>}
      </div>
    </aside>
  );
}

async function remove(c: Connection, current: boolean) {
  const all = listConnections();
  // The last connection through a Quark Cloud takes its sign-in with it, so none is left behind.
  if (c.control && remoteAvailable() && !all.some((x) => x.id !== c.id && sameCloud(x.control, c.control))) {
    await signOut(c.control).catch(() => { /* already signed out, or Quark Cloud is unreachable */ });
  }
  if (c.id !== "local" && c.kind !== "cloud") await endPairing(c.address).catch(() => { /* another signed-in device can end it there */ });
  if (current) {
    const next = all.find((x) => x.id !== c.id);
    switchTo(next ?? { id: "local", kind: "local", name: "", address: "", last_used: "" }, true);
    void start();
  }
  forgetConnection(c.id);
}

function EditForm({ c, current }: { c: Connection; current: boolean }) {
  const editable = c.id !== "local" && c.kind !== "cloud";
  const address = c.kind === "cloud" ? c.control ?? c.address : c.address;
  const [name, setName] = useState(c.name);
  const [url, setUrl] = useState(address);
  const [problem, setProblem] = useState<string | null>(null);
  const dirty = name.trim() !== c.name || url.trim() !== address;
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    let next = c;
    if (editable && url.trim() !== address) {
      const p = parseAddress(url);
      if ("problem" in p) { setProblem(p.problem); return; }
      const taken = listConnections().find((x) => x.id !== c.id && x.id === addressId(p.address));
      if (taken) { setProblem(`That is already here as ${taken.name}.`); return; }
      next = changeAddress(c, p.address);
      setUrl(p.address);
    }
    setProblem(null);
    if (name.trim() !== c.name) next = renameConnection(next, name);
    setName(next.name);
    if (next.id !== c.id) {
      // A sign-in belongs to the address it was made for.
      void endPairing(c.address).catch(() => {});
      if (current) void start();
      go({ name: "connections", id: next.id });
    }
  };
  return (
    <form className="m-0 flex min-w-0 flex-col gap-4" onSubmit={save} data-person-text="1">
      {c.id !== "local" && (
        <Field label="Name">
          <TextInput value={name} onChange={(e) => setName(e.target.value)} placeholder={c.own_name || host(address)} data-testid="connection-name" />
        </Field>
      )}
      <Field label="Address" error={problem}
        hint={c.id === "local" ? "The Quark installed on this computer."
          : editable ? "Checked when you save." : "For a different Quark Cloud, add another connection."}>
        <TextInput mono value={url} readOnly={!editable} invalid={!!problem} spellCheck={false} autoComplete="off" data-testid="connection-address"
          onChange={(e) => { setUrl(e.target.value); setProblem(null); }} />
      </Field>
      {dirty && (
        <div className="flex gap-2">
          <Button type="submit" data-testid="connection-save">Save</Button>
          <Button kind="quiet" onClick={() => { setName(c.name); setUrl(address); setProblem(null); }}>Cancel</Button>
        </div>
      )}
    </form>
  );
}

/** What a check found, as facts that read on their own. */
export function checkFacts(c: Connection, r: ConnectionCheck): [PillState, string][] {
  switch (r.state) {
    case "ok": return [
      ["done", "Quark answers at this address"],
      r.mismatch ? ["failed", r.mismatch] : ["done", `Quark ${r.version} works with this app`],
      ...(c.kind === "cloud" ? [["done", "Awake"] as [PillState, string]] : []),
    ];
    case "asleep": return [["done", "Quark Cloud answers"], ["idle", "Asleep. It wakes when you open it."]];
    case "signed_out": return [["needs", r.needsCode ? "It asks this computer to sign in with a code." : "Signed out. Sign in to see its projects."]];
    case "down": return [["failed", `${r.detail ?? "Nothing answered"}.`.replace(/\.\.$/, ".")]];
  }
}

function Status({ x: { c, status } }: { x: ShownConnection }) {
  const [r, setR] = useState<ConnectionCheck | null>(null);
  const [checking, setChecking] = useState(false);
  const turn = useRef(0);
  const check = async () => {
    const mine = ++turn.current;
    setChecking(true);
    const found = await checkConnection(c);
    if (turn.current === mine) { setR(found); setChecking(false); }
  };
  // Again when its sign-in or reach changes, so the facts never contradict the row.
  useEffect(() => { void check(); return () => { turn.current++; }; }, [c.id, status.word === "Signed out"]);
  return (
    <section className={SECTION} data-testid="connection-status">
      <div className="flex items-center justify-between gap-2">
        <h3 className={TITLE}>Status</h3>
        <Button disabled={checking} onClick={() => void check()} data-testid="connection-check">{checking ? "Checking…" : "Check now"}</Button>
      </div>
      <ul className="m-0 flex list-none flex-col gap-2 p-0" aria-live="polite">
        {!r ? <li className="text-dim">Checking…</li> : checkFacts(c, r).map(([state, text]) => (
          <li key={text} className="flex min-w-0 items-center gap-2 text-fg"><StateShape state={state} /><span className="min-w-0 wrap-anywhere">{text}</span></li>
        ))}
      </ul>
      {r?.state === "signed_out" && r.needsCode && (
        <CodeForm address={c.address} onSignedIn={async () => { if (c.id === connectionId()) await start(); await check(); }} />
      )}
    </section>
  );
}

function CloudSection({ c, control }: { c: Connection; control: string }) {
  const signedOut = c.state?.signed_in === false;
  const [who, setWho] = useState<string | null>(null);
  const [org, setOrg] = useState<RemoteDataPlane["org"] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [device, setDevice] = useState(false);
  const { waiting, error: signInError, run, cancel } = useSignIn();
  const others = listConnections().filter((x) => x.id !== c.id && sameCloud(x.control, control));

  useEffect(() => {
    if (signedOut) { setWho(null); setOrg(null); return; }
    let live = true;
    cloudMe(control).then((me) => { if (live && me) setWho(me.user.login ?? me.user.name); }, () => { /* the status above says why */ });
    dataPlanes(control).then((ps) => { if (live) setOrg(ps?.find((p) => p.data_plane.id === c.cluster)?.org ?? null); }, () => {});
    return () => { live = false; };
  }, [control, c.cluster, signedOut]);

  const leave = async () => {
    setBusy(true); setError(null);
    try {
      await signOut(control);
      for (const x of [c, ...others]) reportConnectionState({ signed_in: false }, x.id);
      // The window's own stream still holds a token: start again, which finds it signed out.
      if (listConnections().some((x) => sameCloud(x.control, control))) void start();
    } catch (e) { setError(errText(e)); } finally { setBusy(false); }
  };

  return (
    <section className={SECTION} data-testid="connection-cloud">
      <h3 className={TITLE}>Quark Cloud</h3>
      <div className="flex min-w-0 items-center justify-between gap-2">
        <span className={LINE}>{signedOut ? "Signed out" : who ? <>Signed in as <b>{who}</b></> : "Signed in"}</span>
        {signedOut
          ? <Button disabled={waiting} data-testid="connection-sign-in" onClick={() => void run(control)}>{waiting ? "Waiting for the browser…" : "Sign in"}</Button>
          : <Button kind="quiet" disabled={busy} data-testid="connection-sign-out" onClick={() => void leave()}>{busy ? "Signing out…" : "Sign out"}</Button>}
      </div>
      {waiting && <div><Button kind="quiet" onClick={cancel}>Cancel</Button></div>}
      {!signedOut && others.length > 0 && <FieldHint>Signing out also covers {others.map((x) => x.name).join(", ")}.</FieldHint>}
      {(error ?? signInError) && <FieldError>{error ?? signInError}</FieldError>}
      {!signedOut && org && <GitHubLink control={control} org={org} />}
      {!signedOut && (
        <div className="flex min-w-0 items-center justify-between gap-2">
          <span className={LINE}>Sign in another device</span>
          <Button kind="quiet" data-testid="connection-enter-code" onClick={() => setDevice(true)}>Enter code</Button>
        </div>
      )}
      {device && <ApproveDevice control={control} initial="" onClose={() => setDevice(false)} />}
    </section>
  );
}

/** Which GitHub an org's agents clone and push with: the Quark GitHub App, installed on
 * an account or organization, and linked here by an org admin. */
function GitHubLink({ control, org }: { control: string; org: RemoteDataPlane["org"] }) {
  const [g, setG] = useState<OrgGitHub | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () => orgGitHub(control, org.id).then((x) => { setG(x); setError(null); }, (e) => setError(errText(e)));
  useEffect(() => { void load(); }, [control, org.id]);
  const link = (id: number) => linkGitHub(control, org.id, id).then(load, (e) => setError(errText(e)));
  const admin = org.role === "admin" || org.role === "owner";
  return (
    <div className="flex min-w-0 flex-col gap-2" data-testid={`github-${org.name}`}>
      <span className={LINE}>GitHub for {org.name}: {error ? <span className="text-red">{error}</span>
        : !g ? "…"
          : !g.ready ? "not set up on this Quark Cloud yet"
            : g.installation ? <>linked to <b>{g.installation.account}</b></>
              : admin ? "not linked" : "not linked yet; an admin of this org links it"}</span>
      {g?.ready && !g.installation && admin && (
        <div className="flex flex-wrap gap-2">
          {g.linkable.map((i) => <Button key={i.id} onClick={() => void link(i.id)} data-person-text="1">{`Link ${i.account}`}</Button>)}
          {g.install_url && <Button kind="quiet" onClick={() => void openExternal(g.install_url!)}>Install the Quark app on GitHub</Button>}
          <Button kind="quiet" onClick={() => void load()}>Check again</Button>
        </div>
      )}
    </div>
  );
}

/** Signs another client in as you: the CLI or the iOS app shows a code (or a QR code that
 * opens this), you see which device asks, and approve it. It gets its own sign-in. */
function ApproveDevice({ control, initial, onClose }: { control: string; initial: string; onClose: () => void }) {
  const [code, setCode] = useState(initial);
  const [asking, setAsking] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const lookup = async () => setAsking((await deviceLookup(control, code)).device);
  useEffect(() => { if (initial) lookup().catch((e) => setError(errText(e))); }, [initial]);
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form={!asking && !done} testid="approve-device" person
      title={done ? `Signed in ${done}` : asking ? `Sign in ${asking} as you?` : "Sign in another device"}
      keep={done ? undefined : "Cancel"} action={done ? "Done" : asking ? "Approve" : "Continue"} running={asking ? "Approving…" : "Looking it up…"}
      canAct={!!done || !!asking || code.replace(/[^a-z0-9]/gi, "").length === 8}
      onAction={async () => {
        if (done) return;
        setError(null);
        if (!asking) { await lookup(); return false; }
        setDone((await deviceApprove(control, code)).device);
        return false;
      }}>
      {done ? "It has its own sign-in now."
        : asking ? <>It gets its own sign-in to {host(control)} as you. Approve only a device you have in front of you.</>
          : (
            <Field label="Code on the device" error={error}>
              <TextInput mono value={code} onChange={(e) => { setCode(e.target.value); setError(null); }} placeholder="BCDF-GHJK"
                aria-label="Device code" autoComplete="off" spellCheck={false} />
            </Field>
          )}
    </Dialog>
  );
}

// ---- adding one ---------------------------------------------------------------

type Kind = "cloud" | "address";

function AddDialog({ open, onClose, showing }: { open: boolean; onClose: () => void; showing: string }) {
  const canCloud = remoteAvailable();
  const [kind, setKind] = useState<Kind>("cloud");
  const [address, setAddress] = useState("");
  const [name, setName] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const [added, setAdded] = useState<Connection[] | null>(null);
  // The address that answered but asks this computer to sign in, and the code typed for it.
  const [asks, setAsks] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [codeProblem, setCodeProblem] = useState<string | null>(null);
  const link = usePairLink();
  const { waiting, error, run, cancel } = useSignIn();
  useEffect(() => {
    if (!open) return;
    setKind(canCloud ? "cloud" : "address"); setAddress(canCloud ? lastControl() : ""); setName(""); setProblem(null); setAdded(null);
    setAsks(null); setCode(""); setCodeProblem(null);
  }, [open]);
  useEffect(() => {
    if (!open || !link) return;
    // From a QR code: filled in, and sent only once the person says so.
    setPairLink(null);
    const p = parseAddress(link.address);
    setKind("address"); setAddress(link.address); setCode(link.code);
    if ("problem" in p) setProblem(p.problem); else setAsks(p.address);
  }, [open, link]);
  const close = () => { cancel(); onClose(); };

  const addCloud = async (control: string) => {
    if (!await run(control)) return;
    const ready = (await dataPlanes(control)).filter((p) => p.data_plane.status === "active");
    if (ready.length === 0) { setProblem("You're signed in, but there is no Quark for you there yet. Create a project in the console, then add it again."); return; }
    const cs = rememberClusters(control, ready.map((p) => p.data_plane));
    // One name can only be for one connection.
    setAdded(cs.length === 1 && name.trim() ? [renameConnection(cs[0], name)] : cs);
  };
  const act = async () => {
    if (added) {
      if (added.length === 1) showConnection(added[0]);
      return added.length === 1 ? false : undefined;
    }
    setProblem(null);
    const p = parseAddress(address, kind);
    if ("problem" in p) { setProblem(p.problem); return false; }
    if (kind === "cloud") {
      // Not awaited: the browser may take minutes, and Cancel has to work meanwhile.
      addCloud(p.address).catch((e) => setProblem(errText(e)));
      return false;
    }
    const taken = listConnections().find((c) => c.id === addressId(p.address));
    // Signing in again to one that is here is fine; adding it twice is not.
    if (taken && asks !== p.address) { setProblem(`That is already here as ${taken.name}.`); return false; }
    if (asks === p.address) {
      try { await signInWithCode(p.address, code); } catch (e) { setCodeProblem(errText(e)); return false; }
    }
    const r = await checkConnection({ id: addressId(p.address), kind: "local", name: "", address: p.address, last_used: "" });
    if (r.needsCode) { setAsks(p.address); return false; }
    if (r.state === "down") {
      // A verify-quark page refuses another daemon outright; saying "check
      // that Quark is running there" would send the person the wrong way.
      setProblem(/quark-verify: blocked/i.test(r.detail ?? "") ? r.detail! : `${r.detail ?? "Nothing answered"} at ${p.address}. Check that Quark is running there.`);
      return false;
    }
    if (r.mismatch) { setProblem(r.mismatch); return false; }
    const c = taken ?? addAddress(p.address, name);
    void checkConnection(c);
    setAdded([c]);
    return false;
  };

  const names = added?.map((c) => c.name).join(", ");
  return (
    <Dialog open={open} onOpenChange={(o) => { if (!o) close(); }} form testid="add-connection" person
      title={added ? `${names}: ${added[0].kind === "cloud" ? "signed in and added" : "added"}` : "Add connection"}
      keep={!added ? "Cancel" : added.length === 1 ? "Stay here" : undefined}
      action={added ? (added.length === 1 ? "Switch now" : "Done") : kind === "cloud" ? "Sign in" : asks ? "Sign in and add" : "Check and add"}
      running={asks ? "Signing in…" : "Checking…"} canAct={!!added || (!!address.trim() && !waiting && (!asks || isWholeCode(code)))} onAction={act}>
      {added ? <p className={LINE}>This window is still on <b>{showing}</b>. Switch whenever you like, from the top of the left list.</p> : <>
        {canCloud && (
          <Field label="What to connect to" group>
            <OptionCards<Kind> name="connection-kind" value={kind}
              onChange={(k) => { setKind(k); setProblem(null); cancel(); setAddress(k === "cloud" ? lastControl() : ""); setAsks(null); }}
              options={[
                { value: "cloud", label: "Quark Cloud", description: "Your team's Quark. You sign in through the browser." },
                { value: "address", label: "Another address", description: "A Quark you run yourself, such as a dev build on another port." },
              ]} />
          </Field>
        )}
        <Field label="Address" error={problem}>
          <TextInput mono value={address} disabled={waiting} invalid={!!problem} spellCheck={false} autoComplete="url" data-testid="add-connection-address"
            onChange={(e) => { setAddress(e.target.value); setProblem(null); setAsks(null); }}
            placeholder={kind === "cloud" ? "https://quark.example.com" : "http://127.0.0.1:7390"} />
        </Field>
        {asks && <CodeField value={code} error={codeProblem} onChange={(v) => { setCode(v); setCodeProblem(null); }} />}
        <Field label="Name (optional)">
          <TextInput value={name} disabled={waiting} onChange={(e) => setName(e.target.value)} placeholder={kind === "cloud" ? "Acme" : "Dev build"} data-testid="add-connection-name" />
        </Field>
        {waiting && <Banner tone="info" title="Waiting for the browser…">Finish signing in there, then come back.</Banner>}
        {error && <Banner tone="danger" title="Sign in didn't work.">{error}</Banner>}
      </>}
    </Dialog>
  );
}

// ---- the rest of the screen ---------------------------------------------------

function LaunchChoice({ list }: { list: ShownConnection[] }) {
  const chosen = launchChoice();
  const value = list.some((x) => x.c.id === chosen) ? chosen! : "";
  return (
    <SettingGroup title="Starting Quark">
      <SettingRow title="When Quark starts, open" help="Windows you open on a connection keep their own." testid="connections-launch"
        control={
          <Select value={value} onValueChange={(v) => setLaunchChoice(v || null)} aria-label="When Quark starts, open" className="w-[220px]" person>
            <option value="">The last one used</option>
            {list.map((x) => <option key={x.c.id} value={x.c.id}>{x.c.name}</option>)}
          </Select>
        } />
    </SettingGroup>
  );
}

const MOVE_OFFER_KEY = "quark.moveOffer.dismissed";

/** With a Quark Cloud signed in and this window elsewhere: the projects here, each with a link to move it (quark#614). */
function MoveOffer() {
  // Filtered outside the selector: one that builds a new array on every call never settles, and
  // React gives up with "Maximum update depth exceeded".
  const all = useStore((s) => s.projects);
  const projects = useMemo(() => Object.values(all).filter((p) => !p.archived_at), [all]);
  const [dismissed, setDismissed] = useState(() => {
    try { return localStorage.getItem(MOVE_OFFER_KEY) === "1"; } catch { return false; }
  });
  if (dismissed || projects.length === 0) return null;
  const notNow = () => {
    try { localStorage.setItem(MOVE_OFFER_KEY, "1"); } catch { /* storage unavailable */ }
    setDismissed(true);
  };
  return (
    <SettingGroup title="Move projects to Quark Cloud" question="No sign-in moves with them" testid="move-offer">
      {projects.map((p) => (
        <div key={p.id} className="flex min-w-0 items-center justify-between gap-3 px-4 py-2.5">
          <ProjectLabel project={p.id} size="sm" />
          <ButtonLink data-testid={`move-offer-${p.id}`}
            href={href({ name: "settings", project: p.id, group: "lifecycle", setting: "where-it-runs" })}>Move to Quark Cloud…</ButtonLink>
        </div>
      ))}
      <div className="px-4 py-2.5"><Button kind="quiet" onClick={notNow} data-testid="move-offer-dismiss">Not now</Button></div>
    </SettingGroup>
  );
}
