// Parts of the app that load on demand (the terminal, diagrams) are files of their own, with a hash
// of their content in the name. An update replaces them all, so a page opened before it asks for a
// file that is gone. This says why a part didn't load: Quark was updated, it can't be reached, or
// neither. Once it was updated the app offers a reload (shell/UpdatedBar); it never reloads by
// itself, since that would lose what is typed in an open form.
import { useSyncExternalStore } from "react";

/** `updated`: this page is older than the Quark that serves it, so only a reload gets the part. */
export type PartFailure = "updated" | "unreachable" | "failed";

export class PartError extends Error {
  constructor(readonly why: PartFailure) {
    super(why === "updated" ? "Quark was updated after this page was opened. Reload the page to use the new version."
      : why === "unreachable" ? "Quark can't be reached, so this part of it didn't load."
        : "This part of Quark didn't load.");
  }
}

let updated = false;
const listeners = new Set<() => void>();

/** Whether a part didn't load because Quark was updated since this page was opened. */
export function useUpdated(): boolean {
  return useSyncExternalStore((f) => { listeners.add(f); return () => { listeners.delete(f); }; }, () => updated);
}

/** The address of a page's own script: its name changes with every build that changes the app. */
export function entryScript(html: string, base: string): string | null {
  for (const [tag] of html.matchAll(/<script\b[^>]*>/gi)) {
    const src = /\ssrc="([^"]+)"/i.exec(tag)?.[1];
    if (src && /\stype="module"/i.test(tag)) return new URL(src, base).href;
  }
  return null;
}

/** Compares this page's script with the one its server names now. `own` is null when unknown. */
export async function whyNotLoaded(own: string | null, page: string): Promise<PartFailure> {
  let html: string;
  try {
    const r = await fetch(page, { cache: "no-store", signal: AbortSignal.timeout(10_000) });
    // Something in front of Quark answers for it.
    if (r.status >= 500) return "unreachable";
    // Sent elsewhere, such as to sign in: that page's script says nothing about this one.
    if (!r.ok || r.redirected) return "failed";
    html = await r.text();
  } catch {
    return "unreachable";
  }
  const now = entryScript(html, page);
  return own && now && now !== own ? "updated" : "failed";
}

let asking: Promise<PartFailure> | null = null;

function diagnose(): Promise<PartFailure> {
  if (updated) return Promise.resolve("updated");
  const own = document.querySelector<HTMLScriptElement>('script[type="module"][src]')?.src ?? null;
  asking ??= whyNotLoaded(own, location.href.split("#")[0]).then((why) => {
    if (why === "updated") { updated = true; listeners.forEach((f) => f()); }
    return why;
  }).finally(() => { asking = null; });
  return asking;
}

/** Whether an error is a browser's way of saying a script didn't load, not one the script threw. */
export function isLoadFailure(e: unknown): boolean {
  return e instanceof Error
    && /dynamically imported module|importing a module script failed|not a valid javascript mime type/i.test(e.message);
}

/** The error to show for one a part's script gave: why it didn't load, or the error itself. */
export async function partError(e: unknown): Promise<unknown> {
  return isLoadFailure(e) ? new PartError(await diagnose()) : e;
}

type Import = (url: string) => Promise<Record<string, unknown>>;
const importUrl: Import = (url) => import(/* @vite-ignore */ url);
let tries = 0;

/**
 * Loads a part and returns its export `name`. Chromium remembers that a module failed to load and
 * never asks for that address again, so a failed one is asked for once more under a new address;
 * otherwise trying again could not work until the page is reloaded.
 */
export async function loadPart<M extends object, K extends keyof M & string>(load: () => Promise<M>, name: K, again: Import = importUrl): Promise<M[K]> {
  try {
    return (await load())[name];
  } catch (e) {
    if (isLoadFailure(e)) {
      const url = /https?:\/\/\S+/.exec((e as Error).message)?.[0];
      if (url) {
        try {
          const part = await again(`${url}${url.includes("?") ? "&" : "?"}again=${++tries}`) as M;
          if (name in part) return part[name];
        } catch { /* the first error says it */ }
      } else {
        // WebKit says only "Importing a module script failed." — no address to ask under
        // another name. Asking again is the retry: a browser that remembers the failure
        // answers from memory without a request, so it costs nothing there, and one that
        // does not (WebKit, Firefox) gets a real second request.
        try { return (await load())[name]; } catch { /* the first error says it */ }
      }
    }
    throw await partError(e);
  }
}

/** Notices any part that fails to load in a built app, also one a library loads for itself. */
export function watchParts() {
  window.addEventListener("vite:preloadError", () => { void diagnose(); });
}
