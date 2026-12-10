// Sign in to a Quark control plane and pick a data plane to work in (desktop app only).
import { useState } from "react";
import { remoteConnection } from "../api";
import { dataPlanes, lastControl, leaveRemote, signIn, connectDataPlane, type RemoteDataPlane } from "../remote";
import { start } from "../store";

export function RemotePanel({ onClose }: { onClose: () => void }) {
  const current = remoteConnection();
  const [control, setControl] = useState(current?.control ?? lastControl());
  const [who, setWho] = useState<string | null>(null);
  const [planes, setPlanes] = useState<RemoteDataPlane[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (what: string, f: () => Promise<void>) => {
    setBusy(what);
    setError(null);
    try { await f(); } catch (e: any) { setError(String(e?.message ?? e)); } finally { setBusy(null); }
  };
  const doSignIn = () => run("Waiting for the browser…", async () => {
    const me = await signIn(control);
    setWho(me.user.login ?? me.user.name);
    setPlanes(await dataPlanes(control));
  });
  const doList = () => run("Loading…", async () => setPlanes(await dataPlanes(control)));
  const connect = (dp: RemoteDataPlane) => run(`Connecting to ${dp.data_plane.name}…`, async () => {
    await connectDataPlane(control, dp);
    void start();
    onClose();
  });
  const local = (signOut: boolean) => run("…", async () => {
    await leaveRemote(current?.control ?? control, signOut);
    void start();
    onClose();
  });

  return (
    <div className="remote-panel" role="dialog" aria-label="Remote Quark" data-testid="remote-panel"
      onKeyDown={(e) => { if (e.key === "Escape") onClose(); }}>
      <div className="remote-head">
        <strong>Quark in the cloud</strong>
        <button className="link" onClick={onClose} aria-label="Close">✕</button>
      </div>
      {current && (
        <p className="remote-line">Connected to <strong>{current.name ?? current.dataPlane}</strong>.{" "}
          <button className="link" onClick={() => local(false)}>Use this computer's daemon</button>{" · "}
          <button className="link" onClick={() => local(true)}>Sign out</button>
        </p>
      )}
      <form className="daemon-form" onSubmit={(e) => { e.preventDefault(); void doSignIn(); }}>
        <input value={control} onChange={(e) => setControl(e.target.value)} placeholder="https://… control plane"
          aria-label="Control plane URL" autoFocus={!current} />
        <button className="btn small" type="submit" disabled={!control.trim() || !!busy}>Sign in</button>
        {!planes && control.trim() && <button className="btn small" type="button" disabled={!!busy} onClick={doList}>List data planes</button>}
      </form>
      {who && <p className="remote-line">Signed in as <strong>{who}</strong>.</p>}
      {busy && <p className="remote-line">{busy}</p>}
      {error && <p className="remote-line bad">{error}</p>}
      {planes && (planes.length === 0
        ? <p className="remote-line">No data planes in your orgs yet.</p>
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
    </div>
  );
}
