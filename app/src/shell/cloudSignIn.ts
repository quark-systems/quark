// Signing in to Quark Cloud from a screen: the person finishes in their browser, so the screen
// waits, says so, and can be left at any time. Signing in never moves the window by itself.
import { useEffect, useRef, useState } from "react";
import { checkConnection, listConnections, reportConnectionState } from "../connections";
import { remoteConnection } from "../api/client";
import { signIn } from "../remote";
import { start } from "../store";
import { errText } from "../util";

export const sameCloud = (a?: string | null, b?: string | null) => !!a && !!b && a.trim().replace(/\/$/, "") === b.trim().replace(/\/$/, "");

/** `run(control)` signs in and resolves to who, or null when it failed or the screen was left. */
export function useSignIn() {
  const [waiting, setWaiting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const turn = useRef(0);
  useEffect(() => () => { turn.current++; }, []);
  const run = async (control: string): Promise<string | null> => {
    const mine = ++turn.current;
    setWaiting(true); setError(null);
    try {
      const me = await signIn(control);
      signedIn(control);
      if (turn.current !== mine) return null;
      setWaiting(false);
      return me.user.login ?? me.user.name;
    } catch (e) {
      if (turn.current === mine) { setWaiting(false); setError(errText(e)); }
      return null;
    }
  };
  const cancel = () => { turn.current++; setWaiting(false); setError(null); };
  return { waiting, error, run, cancel };
}

/** Every connection through `control` works again: say so, and start the window if it shows one. */
function signedIn(control: string) {
  for (const c of listConnections()) {
    if (!sameCloud(c.control, control)) continue;
    reportConnectionState({ signed_in: true, last_error: null }, c.id);
    void checkConnection(c);
  }
  if (sameCloud(remoteConnection()?.control, control)) void start();
}
