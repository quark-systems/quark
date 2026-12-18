// Sign in to a Quark control plane and pick a data plane to work in (desktop app only).
import { useEffect, useState } from "react";
import { openExternal } from "../links";
import { remoteConnection } from "../api";
import { dataPlanes, deviceApprove, deviceLookup, lastControl, leaveRemote, linkGitHub, orgGitHub, signIn, connectDataPlane,
  type DeviceCodeLink, type OrgGitHub, type RemoteDataPlane } from "../remote";
import { start, useStore } from "../store";
import { href } from "../nav";
import { rememberClusters } from "../connections";
import { Icon, ProjectLabel } from "../ui";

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
    <div className="remote-panel" role="dialog" aria-label="Remote Quark" data-testid="remote-panel"
      onKeyDown={(e) => { if (e.key === "Escape") onClose(); }}>
      <div className="remote-head">
        <strong>Quark Cloud</strong>
        <button className="link" onClick={onClose} aria-label="Close"><Icon name="close" size={12} /></button>
      </div>
      {current && (
        <p className="remote-line">Connected to <strong>{current.name ?? current.dataPlane}</strong>.{" "}
          <button className="link" onClick={() => local(false)}>Use this computer's daemon</button>{" · "}
          <button className="link" onClick={() => local(true)}>Sign out</button>
        </p>
      )}
      <form className="daemon-form" onSubmit={(e) => { e.preventDefault(); void doSignIn(); }}>
        <input value={control} onChange={(e) => setControl(e.target.value)} placeholder="https://… Quark Cloud address"
          aria-label="Quark Cloud address" autoFocus={!current} />
        <button className="btn small" type="submit" disabled={!control.trim() || !!busy}>Sign in</button>
        {!planes && control.trim() && <button className="btn small" type="button" disabled={!!busy} onClick={doList}>List clusters</button>}
      </form>
      {who && <p className="remote-line">Signed in as <strong>{who}</strong>.</p>}
      {who && !current && <MoveOffer onPick={onClose} />}
      {busy && <p className="remote-line">{busy}</p>}
      {error && <p className="remote-line bad">{error}</p>}
      {planes && (planes.length === 0
        ? <p className="remote-line">No Quark Clusters in your orgs yet.</p>
        : <ul className="remote-list">
          {planes.map((p) => (
            <li key={p.data_plane.id}>
              <span><strong>{p.data_plane.name}</strong> · {p.org.name} · {p.data_plane.region} · {p.data_plane.status}</span>
              <button className="btn small" disabled={!!busy || p.data_plane.status !== "active"} onClick={() => connect(p)}
                data-testid={`connect-${p.data_plane.name}`}>
                {current?.dataPlane === p.data_plane.id ? "Reconnect" : "Connect"}
              </button>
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
  const projects = useStore((s) => Object.values(s.projects).filter((p) => !p.archived_at));
  const [dismissed, setDismissed] = useState(() => {
    try { return localStorage.getItem(MOVE_OFFER_KEY) === "1"; } catch { return false; }
  });
  if (dismissed || projects.length === 0) return null;
  const notNow = () => {
    try { localStorage.setItem(MOVE_OFFER_KEY, "1"); } catch { /* storage unavailable */ }
    setDismissed(true);
  };
  return (
    <div className="remote-device" data-testid="move-offer">
      <strong>{projects.length === 1 ? "1 project is on Local" : `${projects.length} projects are on Local`}</strong>
      <p className="remote-line">Move one to your Cluster from its settings. No sign-in moves with it.</p>
      <ul className="remote-list">
        {projects.map((p) => (
          <li key={p.id}>
            <ProjectLabel project={p.id} size="sm" />
            <a className="btn small" onClick={onPick} data-testid={`move-offer-${p.id}`}
              href={href({ name: "settings", project: p.id, group: "lifecycle", setting: "where-it-runs" })}>Move to Quark Cloud…</a>
          </li>
        ))}
      </ul>
      <button className="link" onClick={notNow} data-testid="move-offer-dismiss">Not now</button>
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
    <div className="remote-device" data-testid="approve-device">
      <strong>Sign in another device</strong>
      {asking ? (
        <p className="remote-line">
          <strong>{asking}</strong> wants to sign in to Quark Cloud as you.{" "}
          <button className="btn small" onClick={approve} data-testid="approve-device-yes">Approve</button>{" "}
          <button className="link" onClick={() => setAsking(null)}>Cancel</button>
        </p>
      ) : (
        <form className="daemon-form" onSubmit={(e) => { e.preventDefault(); lookup(); }}>
          <input value={code} onChange={(e) => setCode(e.target.value)} placeholder="Code shown on the device, like BCDF-GHJK"
            aria-label="Device code" autoComplete="off" spellCheck={false} />
          <button className="btn small" type="submit" disabled={code.replace(/[^a-z0-9]/gi, "").length !== 8}>Continue</button>
        </form>
      )}
      {done && <p className="remote-line">Signed in <strong>{done}</strong>.</p>}
      {error && <p className="remote-line bad">{error}</p>}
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
    <div className="remote-line" data-testid={`github-${org.name}`}>
      <strong>GitHub</strong> for {org.name}:{" "}
      {error ? <span className="bad">{error}</span>
        : !g ? "…"
        : !g.ready ? "not set up on this control plane yet."
        : g.installation ? <>linked to <strong>{g.installation.account}</strong>.</>
        : org.role !== "admin" ? "not linked yet; an admin of this org links it."
        : <>
          not linked.{" "}
          {g.linkable.map((i) => (
            <button key={i.id} className="btn small" onClick={() => void link(i.id)}>Link {i.account}</button>
          ))}{" "}
          {g.install_url && <button className="link" onClick={() => void openExternal(g.install_url)}>
            Install the Quark app on GitHub</button>}
          {g.install_url && <>{" · "}<button className="link" onClick={() => void load()}>Check again</button></>}
        </>}
    </div>
  );
}
