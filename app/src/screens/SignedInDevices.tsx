// The devices signed in to this window's own Quark with a code: who they are, a way to end one's
// sign-in, and a code for one more. Shown only when that Quark signs devices in this way.
import React, { useEffect, useRef, useState } from "react";
import { api, type PairedDevice, type PairingCode } from "../api";
import { CopyField, Button, Dialog, FieldError, Fit, SecretBox } from "../ui";
import { ago, errText } from "../util";

const LINE = "m-0 leading-normal text-dim wrap-anywhere";
/** How often to look for the new device while its code is on the screen. */
const LOOK_MS = 2_000;

export function SignedInDevices() {
  const [list, setList] = useState<PairedDevice[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ending, setEnding] = useState<PairedDevice | null>(null);
  const [adding, setAdding] = useState(false);
  const load = () => api.pairedDevices().then((l) => { setList(l); setError(null); }, (e) => setError(errText(e)));
  useEffect(() => { void load(); }, []);
  return (
    <section className="flex min-w-0 flex-col gap-2.5 border-t border-line pt-4 font-sans text-control" data-testid="signed-in-devices">
      <div className="flex items-center justify-between gap-2">
        <h3 className="m-0 font-sans text-control font-semibold text-fg">Signed-in devices</h3>
        <Button data-testid="device-add" onClick={() => setAdding(true)}>Sign in a device</Button>
      </div>
      {error && <FieldError>{error}</FieldError>}
      {list?.length === 0 && <p className={LINE}>None yet. A device signs in once, with a code from here.</p>}
      {list && list.length > 0 && (
        <ul className="m-0 flex list-none flex-col gap-2 p-0">
          {list.map((d) => (
            <li key={d.id} className="flex min-w-0 items-center gap-2" data-testid={`device-${d.id}`}>
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <Fit className="text-fg">{d.name}</Fit>
                <span className="text-s text-faint">{d.current ? "This device" : `Last seen ${ago(d.last_seen_at)}`}</span>
              </span>
              <Button kind="quiet" aria-label={`Sign out ${d.name}`} onClick={() => setEnding(d)}>Sign out</Button>
            </li>
          ))}
        </ul>
      )}
      {ending && (
        <Dialog open onOpenChange={(o) => { if (!o) setEnding(null); }} danger testid="end-device" person title={`Sign out ${ending.name}?`}
          keep="Keep it signed in" action="Sign out" running="Signing out…"
          onAction={async () => { await api.endPairedDevice(ending.id); await load(); }}>
          {ending.current ? "This is the device you are using. It needs a new code to come back." : "It stops at once, and needs a new code to come back."}
        </Dialog>
      )}
      {adding && <DeviceCodeDialog known={list ?? []} onClose={() => { setAdding(false); void load(); }} />}
    </section>
  );
}

/** A code for one more device, until it is used: then who used it. */
function DeviceCodeDialog({ known, onClose }: { known: PairedDevice[]; onClose: () => void }) {
  const [code, setCode] = useState<PairingCode | null>(null);
  const [joined, setJoined] = useState<PairedDevice | null>(null);
  const [error, setError] = useState<string | null>(null);
  const before = useRef(new Set(known.map((d) => d.id)));
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current) return; // once, though React may run this twice in development
    asked.current = true;
    api.newPairingCode().then(setCode, (e) => setError(errText(e)));
  }, []);
  useEffect(() => {
    if (!code || joined) return;
    const t = setInterval(() => {
      api.pairedDevices().then((l) => {
        const d = l.find((x) => !before.current.has(x.id));
        if (d) setJoined(d);
      }, () => { /* looked again soon */ });
    }, LOOK_MS);
    return () => clearInterval(t);
  }, [code, joined]);
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="device-code" person title={joined ? `${joined.name} is signed in` : "Sign in a device"}
      action="Done" onAction={() => {}}>
      {joined ? <p className={LINE}>It has a sign-in of its own, which you can end here.</p>
        : error ? <FieldError>{error}</FieldError>
          : !code ? <p className={LINE}>Getting a code…</p>
            : (
              <SecretBox className="flex min-w-0 flex-col gap-3.5">
                {code.qr && (
                  // Dark on white in either theme: a camera needs the contrast, and the white edge.
                  <svg viewBox={`-4 -4 ${code.qr.size + 8} ${code.qr.size + 8}`} className="size-44 self-center rounded-m bg-white" role="img"
                    aria-label="QR code with the address and the code" shapeRendering="crispEdges" data-testid="device-qr"><path d={code.qr.path} fill="black" /></svg>
                )}
                <p className={LINE}>{code.qr ? "Scan it with the device's camera, or add this Quark there by its address and enter the code."
                  : "On the device, add this Quark by its address, or open the address in a browser. Then enter the code."}</p>
                {code.address && <CopyField label="Address" value={code.address} />}
                <output className="self-center font-mono text-[24px] tracking-[0.08em] text-fg" aria-label="Code" data-testid="device-code-value">{code.code}</output>
                <p className={LINE}>It works once, for 10 minutes. Whoever uses it can do everything you can here.</p>
              </SecretBox>
            )}
    </Dialog>
  );
}
