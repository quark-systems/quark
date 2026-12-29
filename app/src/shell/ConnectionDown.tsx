// When the window's connection can't show anything: a page that says which one, why, and the ways
// on, always with a way back to this computer. Once something has loaded it is a bar instead, so
// what is on the screen stays readable.
import React, { useEffect, useState } from "react";
import type { Connection } from "../connections";
import { connectionKind, isHostedPage } from "../api/client";
import { go, parseRoute } from "../nav";
import { start, useStore } from "../store";
import { Banner, Button, StateShape } from "../ui";
import { useSignIn } from "./cloudSignIn";
import { showConnection } from "./ConnectionSwitcher";
import { APART, type Down, useConnections, wayBack } from "./connectionStatus";
import { EnterCodePage } from "./EnterCode";

const where = (c: Connection) => (c.kind === "cloud" ? c.control ?? c.address : c.address).replace(/^https?:\/\//, "");

export function ConnectionDownPage({ why }: { why: Down }) {
  return why === "needs_code" ? <EnterCodePage /> : <NothingToShow why={why} />;
}

function NothingToShow({ why }: { why: "down" | "signed_out" }) {
  const { c } = useConnections().current;
  const back = wayBack(c.id);
  const [trying, setTrying] = useState(false);
  const { waiting, error, run, cancel } = useSignIn();
  const storeError = useStore((s) => s.error);
  // A verify-quark page's guard refuses another quarkd outright (its fetch
  // rejects before anything is sent). Say so, instead of pretending the
  // daemon did not answer: retrying can never get through.
  const blocked = /quark-verify: blocked/i.test(storeError ?? "") ? storeError : null;
  const refused = why === "signed_out";
  // Only Quark Cloud signs in through the browser.
  const out = refused && c.kind === "cloud";
  const retry = async () => { setTrying(true); try { await start({ sameSignin: true }); } finally { setTrying(false); } };
  return (
    <div className="screen scroll grid place-items-center p-7" data-testid="connection-down">
      <div role="alert" className="flex w-full max-w-[480px] min-w-0 flex-col gap-3.5 font-sans text-control text-dim">
        <StateShape state={refused ? "needs" : "warn"} className="scale-150" />
        <h1 className="m-0 font-sans text-[22px] leading-[1.3] font-semibold text-fg wrap-anywhere">
          {out ? `Signed out of ${c.name}` : refused ? `${c.name} refused this device` : blocked ? "This run won't use another connection" : `Can't reach ${c.name}`}
        </h1>
        <p className="m-0 leading-normal wrap-anywhere">
          {waiting ? "Finish signing in in your browser. This page opens your projects when you're done."
            : out ? "Sign in through your browser to see its projects. Your other connections are not affected."
              : refused ? <>What answers at <span className="font-mono text-fg">{where(c)}</span> asks for a sign-in Quark can't give. If something in front of that Quark checks who calls, let this computer through there, then try again.</>
              : blocked ? <>This verify-quark page may only talk to its own run's connection, so it refused <span className="font-mono text-fg">{where(c)}</span>. Relaunch with <span className="font-mono text-fg">--allow-daemon {c.address}</span> to use it, or switch back.</>
              : <>Nothing answered at <span className="font-mono text-fg">{where(c)}</span>. Quark keeps trying while this window is open.</>}
        </p>
        {blocked && <p className="m-0 font-mono leading-normal wrap-anywhere">{blocked}</p>}
        {error && <Banner tone="danger" title="Sign in didn't work.">{error}</Banner>}
        <div className="flex flex-wrap gap-2 pt-1">
          {out
            ? <Button kind="primary" disabled={waiting} data-testid="sign-in-again" onClick={() => void run(c.control ?? "")}>{waiting ? "Waiting for the browser…" : "Sign in"}</Button>
            : <Button kind="primary" disabled={trying} data-testid="connection-retry" onClick={() => void retry()}>{trying ? "Trying…" : "Try again"}</Button>}
          {waiting && <Button onClick={cancel}>Cancel</Button>}
          {back && !waiting && <Button data-testid="connection-back" onClick={() => showConnection(back)}>{`Switch to ${back.name}`}</Button>}
          {c.id !== "local" && !waiting && <Button kind="quiet" onClick={() => go({ name: "connections", id: c.id })}>Edit connection</Button>}
        </div>
      </div>
    </div>
  );
}

/** How long a connection that was working may be quiet before the bar says so: a restart takes less. */
const QUIET_MS = 5_000;

export function ConnectionDownBar() {
  const { c } = useConnections().current;
  const loaded = useStore((s) => !!s.health);
  const authExpired = useStore((s) => s.authExpired);
  const codeNeeded = useStore((s) => s.codeNeeded);
  const lost = useStore((s) => !!s.health && !s.connected && !s.asleep && !s.authExpired);
  const saving = useStore((s) => s.saving);
  const [quiet, setQuiet] = useState(false);
  useEffect(() => {
    if (!lost) { setQuiet(false); return; }
    const t = setTimeout(() => setQuiet(true), QUIET_MS);
    return () => clearTimeout(t);
  }, [lost, c.id]);
  const { waiting, error, run } = useSignIn();
  const back = wayBack(c.id);
  // A hosted page signs in through its gateway, whose sign-in runs on page load, unless its Quark
  // asks for a code: then the page itself does, once nothing is loaded.
  const cloud = connectionKind() === "cloud";
  // Starting over shows the page that asks for the code, or says why it was refused.
  const askAgain = () => { void start(); if (APART.has(parseRoute(location.hash).name)) go({ name: "projects" }); };
  if (authExpired && (loaded || (isHostedPage() && !codeNeeded))) {
    return (
      <div className="session-banner auth-expired" role="alert" data-testid="auth-expired-banner">
        <span className="min-w-0 wrap-anywhere">{codeNeeded ? `This device was signed out of ${c.name}. Sign in with a new code to go on.`
          : !cloud ? "You were signed out. Sign in again to reconnect."
          : error ? `Sign in didn't work. ${error}` : `Signed out of ${c.name}. Sign in to go on.`}</span>
        <span className="spacer" />
        {cloud && back && <Button onClick={() => showConnection(back)}>{`Switch to ${back.name}`}</Button>}
        <Button kind="primary" data-testid="sign-in-again" disabled={waiting}
          onClick={() => { if (codeNeeded || (!cloud && !isHostedPage())) askAgain(); else if (cloud) void run(c.control ?? ""); else location.reload(); }}>
          {waiting ? "Waiting for the browser…" : cloud ? "Sign in" : "Sign in again"}
        </Button>
      </div>
    );
  }
  if (!lost || !quiet) return null;
  if (saving) {
    return (
      <div className="session-banner" role="status" data-testid="saving-snapshot">
        <span className="min-w-0 wrap-anywhere">Saving a snapshot of your work. You can keep typing: what you send goes through in a few seconds.</span>
      </div>
    );
  }
  return (
    <div className="session-banner" role="status" data-testid="connection-lost">
      <span className="min-w-0 wrap-anywhere">Lost {c.name}. Trying again…</span>
      <span className="spacer" />
      {back && <Button onClick={() => showConnection(back)}>{`Switch to ${back.name}`}</Button>}
    </div>
  );
}
