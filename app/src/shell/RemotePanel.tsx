// Sign in to a Quark control plane and pick a data plane to work in (desktop app only).
import { useEffect, useMemo, useState } from "react";
import { openExternal } from "../links";
import { remoteConnection } from "../api";
import { dataPlanes, deviceApprove, deviceLookup, lastControl, leaveRemote, linkGitHub, orgGitHub, signIn, connectDataPlane,
  type DeviceCodeLink, type OrgGitHub, type RemoteDataPlane } from "../remote";
import { start, useStore } from "../store";
import { href } from "../nav";
import { rememberClusters } from "../connections";
import { Button, ButtonLink, cx, FieldError, FieldHint, Icon, IconButton, ProjectLabel, TextInput } from "../ui";

// Text and layout of the panel's parts, on the design system tokens (an opaque popover surface).
const PANEL = "fixed bottom-7 left-2.5 z-50 flex max-h-[calc(100vh-48px)] w-[440px] max-w-[calc(100vw-24px)] flex-col gap-3 overflow-y-auto "
  + "rounded-l border border-line-2 bg-popover p-3.5 font-sans text-control text-fg shadow-popover outline-none";
const LINE = "m-0 font-sans text-control text-dim [&_strong]:font-medium [&_strong]:text-fg";
const SECTION = "flex flex-col gap-2 border-t border-line pt-3";
const TITLE = "font-sans text-control font-semibold text-fg";
const ROW = "flex min-w-0 items-center justify-between gap-2";

export function RemotePanel({ onClose, deviceCode }: { onClose: () => void; deviceCode?: DeviceCodeLink | null }) {
  const current = remoteConnection();
  const [control, setControl] = useState(deviceCode?.control ?? current?.control ?? lastControl());
  const [who, setWho] = useState<string | null>(null);
  const [planes, setPlanes] = useState<RemoteDataPlane[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (what: string, f: () => Promise<void>) => {
    setBusy(what);
    setError(null);
    try { await f(); } catch (e: any) { setError(String(e?.message ?? e)); } finally { setBusy(null); }
  };
  // Every Cluster listed here is offered in the connection switcher too.
  const showPlanes = (ps: RemoteDataPlane[], at: string) => {
    setPlanes(ps);
    rememberClusters(at, ps.filter((p) => p.data_plane.status === "active")
      .map((p) => ({ id: p.data_plane.id, name: p.data_plane.name, address: p.data_plane.address })));
  };
  const doSignIn = () => run("Waiting for the browser…", async () => {
    const me = await signIn(control);
    setWho(me.user.login ?? me.user.name);
    showPlanes(await dataPlanes(control), control.trim());
  });
  const doList = () => run("Loading…", async () => showPlanes(await dataPlanes(control), control.trim()));
  const connect = (dp: RemoteDataPlane) => run(`Connecting to ${dp.data_plane.name}…`, async () => {
    await connectDataPlane(control, dp);
    void start();
    onClose();
  });
  // Connected already: show the data planes (and each org's GitHub link) without a click.
  useEffect(() => {
    if (current && !planes) void dataPlanes(current.control).then((ps) => showPlanes(ps, current.control), () => {});
  }, []);
  const local = (signOut: boolean) => run("…", async () => {
    await leaveRemote(current?.control ?? control, signOut);
    void start();
    onClose();
  });

  return (
    <div className={PANEL} role="dialog" aria-label="Remote Quark" data-testid="remote-panel"
      onKeyDown={(e) => { if (e.key === "Escape") onClose(); }}>
      <div className={ROW}>
        <strong className="font-sans text-m font-semibold text-fg">Quark Cloud</strong>
        <IconButton label="Close" onClick={onClose}><Icon name="close" size={14} /></IconButton>
      </div>
      {current && (
        <div className="flex flex-col gap-2">
          <p className={LINE}>Connected to <strong>{current.name ?? current.dataPlane}</strong>.</p>
          <div className="flex flex-wrap gap-2">
            <Button onClick={() => local(false)}>Use this computer's daemon</Button>
            <Button kind="quiet" onClick={() => local(true)}>Sign out</Button>
          </div>
        </div>
      )}
      <form className="flex flex-col gap-2" onSubmit={(e) => { e.preventDefault(); void doSignIn(); }}>
        <label className="flex flex-col gap-2">
          <span className="font-sans text-control font-medium text-fg">Quark Cloud address</span>
          <TextInput mono value={control} onChange={(e) => setControl(e.target.value)} placeholder="https://quark.example.com"
            autoFocus={!current} spellCheck={false} autoComplete="url" />
        </label>
        <div className="flex flex-wrap justify-end gap-2">
          {!planes && control.trim() && <Button disabled={!!busy} onClick={doList}>List clusters</Button>}
          <Button kind="primary" type="submit" disabled={!control.trim() || !!busy}>Sign in</Button>
        </div>
      </form>
      {who && <p className={LINE}>Signed in as <strong>{who}</strong>.</p>}
      {who && !current && <MoveOffer onPick={onClose} />}
      {busy && <FieldHint>{busy}</FieldHint>}
      {error && <FieldError>{error}</FieldError>}
      {planes && (planes.length === 0
        ? <p className={LINE}>No Quark Clusters in your orgs yet.</p>
        : <ul className="m-0 flex list-none flex-col gap-2 p-0">
          {planes.map((p) => (
            <li key={p.data_plane.id} className={ROW}>
              <span className={cx(LINE, "min-w-0 truncate")}>
                <strong>{p.data_plane.name}</strong> · {p.org.name} · {p.data_plane.region} · {p.data_plane.status}
              </span>
              <Button disabled={!!busy || p.data_plane.status !== "active"} onClick={() => connect(p)}
                data-testid={`connect-${p.data_plane.name}`}>
                {current?.dataPlane === p.data_plane.id ? "Reconnect" : "Connect"}
              </Button>
            </li>
          ))}
        </ul>)}
      {planes && [...new Map(planes.map((p) => [p.org.id, p.org])).values()].map((o) => (
        <GitHubLink key={o.id} control={control} org={o} />
      ))}
      {(planes || deviceCode) && control.trim() && <ApproveDevice control={control.trim()} initial={deviceCode?.code ?? ""} />}
    </div>
  );
}

const MOVE_OFFER_KEY = "quark.moveOffer.dismissed";

/** On signing in from Local: the projects still here, each with a link to move it (quark#614). */
function MoveOffer({ onPick }: { onPick: () => void }) {
  // Select the stored map and filter outside the selector: a selector that builds a new
  // array on every call never settles, and React gives up with "Maximum update depth
  // exceeded", which blanked the whole app right after signing in.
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
    <div className={SECTION} data-testid="move-offer">
      <strong className={TITLE}>{projects.length === 1 ? "1 project is on Local" : `${projects.length} projects are on Local`}</strong>
      <p className={LINE}>Move one to your Cluster from its settings. No sign-in moves with it.</p>
      <ul className="m-0 flex list-none flex-col gap-2 p-0">
        {projects.map((p) => (
          <li key={p.id} className={ROW}>
            <ProjectLabel project={p.id} size="sm" />
            <ButtonLink onClick={onPick} data-testid={`move-offer-${p.id}`}
              href={href({ name: "settings", project: p.id, group: "lifecycle", setting: "where-it-runs" })}>Move to Quark Cloud…</ButtonLink>
          </li>
        ))}
      </ul>
      <div><Button kind="quiet" onClick={notNow} data-testid="move-offer-dismiss">Not now</Button></div>
    </div>
  );
}

/** Signs another client in as you: the CLI or the iOS app shows a code (or a QR code that
 * opens this), you see which device asks, and approve it. It gets its own sign-in. */
function ApproveDevice({ control, initial }: { control: string; initial: string }) {
  const [code, setCode] = useState(initial);
  const [asking, setAsking] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const fail = (e: any) => setError(String(e?.message ?? e));
  const lookup = () => { setError(null); setDone(null); void deviceLookup(control, code).then((d) => setAsking(d.device), fail); };
  const approve = () => void deviceApprove(control, code).then((d) => { setDone(d.device); setAsking(null); setCode(""); }, fail);
  useEffect(() => { if (initial) lookup(); }, [initial]);

  return (
    <div className={SECTION} data-testid="approve-device">
      <strong className={TITLE}>Sign in another device</strong>
      {asking ? (
        <div className="flex flex-col gap-2">
          <p className={LINE}><strong>{asking}</strong> wants to sign in to Quark Cloud as you.</p>
          <div className="flex justify-end gap-2">
            <Button kind="quiet" onClick={() => setAsking(null)}>Cancel</Button>
            <Button kind="primary" onClick={approve} data-testid="approve-device-yes">Approve</Button>
          </div>
        </div>
      ) : (
        <form className="flex items-center gap-2" onSubmit={(e) => { e.preventDefault(); lookup(); }}>
          <TextInput mono value={code} onChange={(e) => setCode(e.target.value)} placeholder="Code on the device, like BCDF-GHJK"
            aria-label="Device code" autoComplete="off" spellCheck={false} />
          <Button type="submit" disabled={code.replace(/[^a-z0-9]/gi, "").length !== 8}>Continue</Button>
        </form>
      )}
      {done && <p className={LINE}>Signed in <strong>{done}</strong>.</p>}
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}

/** Which GitHub an org's agents clone and push with: the Quark GitHub App, installed on
 * an account or organization, and linked here by an org admin. */
function GitHubLink({ control, org }: { control: string; org: RemoteDataPlane["org"] }) {
  const [g, setG] = useState<OrgGitHub | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () => orgGitHub(control, org.id).then(setG, (e) => setError(String(e?.message ?? e)));
  useEffect(() => { void load(); }, [control, org.id]);
  const link = (id: number) => linkGitHub(control, org.id, id).then(load, (e) => setError(String(e?.message ?? e)));

  return (
    <div className={cx(SECTION, LINE)} data-testid={`github-${org.name}`}>
      <p className="m-0"><strong>GitHub</strong> for {org.name}:{" "}
      {error ? <span className="text-red">{error}</span>
        : !g ? "…"
        : !g.ready ? "not set up on this control plane yet."
        : g.installation ? <>linked to <strong>{g.installation.account}</strong>.</>
        : org.role !== "admin" ? "not linked yet; an admin of this org links it."
        : <>
          not linked.{" "}
          {g.linkable.map((i) => (
            <Button key={i.id} className="mr-2" onClick={() => void link(i.id)}>Link {i.account}</Button>
          ))}
        </>}
      </p>
      {g?.ready && !g.installation && org.role === "admin" && g.install_url && (
        <div className="flex flex-wrap gap-2">
          <Button kind="quiet" onClick={() => void openExternal(g.install_url)}>Install the Quark app on GitHub</Button>
          <Button kind="quiet" onClick={() => void load()}>Check again</Button>
        </div>
      )}
    </div>
  );
}
