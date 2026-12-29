// Opening Quark from the console. Each person has one runtime per org, which holds all their
// projects and sleeps when idle. Open Quark goes to it; the first time, it is started and the
// button waits for it. The word "runtime" stays out of what people read here.
import { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError, type CloudCluster, type CloudOrg } from "./api";

/** The Quark app's address for a person's runtime, optionally at a place in it ("#/new"). */
export function quarkHref(runtime: string, at = ""): string {
  return `/dp/${encodeURIComponent(runtime)}/${at}`;
}

/** The runtime that is `me`'s in a list of the org's. A `deleting` one is
 *  going away, so it never counts: a newer one is picked instead. */
export function mine(list: CloudCluster[], me: string): CloudCluster | undefined {
  return list.find((c) => c.created_by === me && c.status !== "deleting");
}

/** How long a first start may take before Open Quark asks for it again. */
const STUCK_MS = 3 * 60_000;

export function useOpenQuark(org: CloudOrg, me: { id: string; name: string }) {
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);

  const open = useCallback(async (at = "") => {
    setError(null);
    try {
      let rt = mine(await api.clusters(org.id), me.id);
      if (rt?.status === "active") { location.assign(quarkHref(rt.id, at)); return; }
      setStarting(true);
      if (!rt) {
        // Another tab may have started it since the list was read: that answer means "it exists", so wait for it.
        // Any other refusal ends the wait with Quark Cloud's message, instead of spinning.
        await api.createCluster(org.id, `${me.name}'s runtime`).catch((e) => {
          if (e instanceof ApiError && e.code === "has_runtime") return;
          if (e instanceof ApiError && e.code === "org_deleting") throw new Error("This org is being deleted, so a new runtime can't be started.");
          throw e;
        });
      }
      let retried = false;
      for (let tries = 0; tries < 100 && alive.current; tries++) {
        rt = mine(await api.clusters(org.id), me.id);
        if (rt?.status === "active") { location.assign(quarkHref(rt.id, at)); return; }
        if (rt?.status === "failed") throw new Error("Quark couldn't start. Try again, or ask an admin to look at Usage.");
        // Still starting long after a start takes: its first start was lost (it restarted before it was ready), so
        // Quark Cloud starts it again, once per press.
        if (rt?.status === "pending" && !retried && Date.now() - Date.parse(rt.created_at) > STUCK_MS) {
          retried = true;
          await api.retryCluster(org.id, rt.id).catch(() => {});
        }
        await new Promise((ok) => setTimeout(ok, 3000));
      }
      if (alive.current) throw new Error("Quark is taking longer than usual to start. Try again in a minute.");
    } catch (e) {
      if (alive.current) { setError(e instanceof Error ? e.message : String(e)); setStarting(false); }
    }
  }, [org.id, me.id, me.name]);

  return { open, starting, error };
}
