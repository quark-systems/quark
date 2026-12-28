// What a window shows when its Quark takes only devices that signed in with a code: one field for
// the code. A page that Quark served signs the browser in (with a cookie the page can't read); the
// desktop app signs this computer in and keeps the sign-in itself.
import React, { useState } from "react";
import { api, ApiError, isHostedPage } from "../api";
import { go } from "../nav";
import { pairWithCode } from "../remote";
import { start } from "../store";
import { Button, Field, Fit, SecretBox, StateShape, TextInput } from "../ui";
import { errText } from "../util";
import { showConnection } from "./ConnectionSwitcher";
import { useConnections, wayBack } from "./connectionStatus";

/** Whether `code` has as many letters as a code does, however it was typed. */
export const isWholeCode = (code: string) => code.replace(/[^a-z0-9]/gi, "").length === 8;

/** The field for a code. */
export function CodeField({ value, onChange, error, disabled }: {
  value: string; onChange: (v: string) => void; error?: React.ReactNode; disabled?: boolean;
}) {
  return (
    <SecretBox>
      <Field label="Code" error={error} hint={<>Run <span className="mono">quarkd pair</span> on the computer this Quark runs on, or open Connections on a device that is signed in and choose Sign in a device. A code works once, for 10 minutes.</>}>
        <TextInput mono value={value} disabled={disabled} invalid={!!error} onChange={(e) => onChange(e.target.value)} placeholder="BCDF-GHJK"
          autoComplete="one-time-code" autoCapitalize="characters" spellCheck={false} data-testid="pair-code" />
      </Field>
    </SecretBox>
  );
}

/** What to call this browser in the list of devices: "Safari on iPhone". */
export function browserName(ua: string = navigator.userAgent): string {
  const browser = /Edg/.test(ua) ? "Edge" : /Firefox|FxiOS/.test(ua) ? "Firefox" : /Chrome|CriOS/.test(ua) ? "Chrome" : /Safari/.test(ua) ? "Safari" : "Browser";
  const on = /iPhone/.test(ua) ? "iPhone" : /iPad/.test(ua) ? "iPad" : /Android/.test(ua) ? "Android" : /Macintosh/.test(ua) ? "Mac"
    : /Windows/.test(ua) ? "Windows" : /Linux|CrOS/.test(ua) ? "Linux" : null;
  return on ? `${browser} on ${on}` : browser;
}

/** Signs this device in to the Quark at `address`. */
export async function signInWithCode(address: string, code: string): Promise<void> {
  if (!isHostedPage()) return pairWithCode(address, code);
  try {
    await api.pairDevice({ code, name: browserName(), kind: "browser" });
  } catch (e) {
    // The desktop shell says the same (crates/quark-client/src/pairing.rs).
    const why = e instanceof ApiError ? e.code : null;
    if (why === "wrong_code") throw new Error("That code doesn't work. It may have been used, or be over 10 minutes old.");
    if (why === "too_many_codes") throw new Error("Too many wrong codes. Wait a minute, then try again.");
    throw e;
  }
}

/** Signs this device in to the Quark at `address`; `children` go beside the button. */
export function CodeForm({ address, onSignedIn, children }: { address: string; onSignedIn: () => void | Promise<void>; children?: React.ReactNode }) {
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busy || !isWholeCode(code)) return;
    setBusy(true); setError(null);
    try {
      await signInWithCode(address, code);
      await onSignedIn();
    } catch (err) { setError(errText(err)); } finally { setBusy(false); }
  };
  return (
    <form onSubmit={(e) => void submit(e)} className="m-0 flex min-w-0 flex-col gap-3.5">
      <CodeField value={code} error={error} disabled={busy} onChange={(v) => { setCode(v); setError(null); }} />
      <div className="flex flex-wrap gap-2 pt-1">
        <Button type="submit" kind="primary" disabled={busy || !isWholeCode(code)} data-testid="pair-submit">{busy ? "Signing in…" : "Sign in"}</Button>
        {children}
      </div>
    </form>
  );
}

export function EnterCodePage() {
  const { c } = useConnections().current;
  const back = wayBack(c.id);
  return (
    <div className="screen scroll grid place-items-center p-7" data-testid="enter-code">
      <div className="flex w-full max-w-[480px] min-w-0 flex-col gap-3.5 font-sans text-control text-dim">
        <StateShape state="needs" className="scale-150" />
        <h1 className="m-0 font-sans text-[22px] leading-[1.3] font-semibold text-fg"><Fit>{`Sign in to ${c.name}`}</Fit></h1>
        <p className="m-0 leading-normal wrap-anywhere">Each device signs in to this Quark once, with a code of its own.</p>
        <CodeForm address={c.address} onSignedIn={start}>
          {!isHostedPage() && back && <Button data-testid="connection-back" onClick={() => showConnection(back)}>{`Switch to ${back.name}`}</Button>}
          {!isHostedPage() && <Button kind="quiet" onClick={() => go({ name: "connections", id: c.id })}>Edit connection</Button>}
        </CodeForm>
      </div>
    </div>
  );
}
