// A browser page trades its cookie for a short token again and again. If the
// cookie now belongs to a different sign-in than the one this page loaded under,
// the page reloads and nothing from the last sign-in stays on screen. A first
// id arriving after the page already loaded data without one starts the page
// afresh in place instead, through the store's `start()`. Only the session's
// id is kept, never the cookie or a token.

import { beginSignin, currentSignin, isHostedPage } from "./api/client";

let known: string | undefined;
let checking: Promise<boolean> | null = null;
/** A reason-to-look event (focus, visibility, online) that arrived while an ask was running.
 *  Its sign-in counter, or null when no such event is waiting. All events that arrive
 *  while one ask runs share the one follow-up ask that runs when it ends. */
let pendingEventSignin: number | null = null;
let pendingEventWaiters: ((reloaded: boolean) => void)[] = [];
let watching = false;
/** The page's own Quark has no session endpoint (404, seen before any id was known): asking again changes nothing while no id is known. */
let noEndpoint = false;
/** The sign-in counter when a 401 with no id known was seen. Asking stays off until a new sign-in begins and moves the counter, or an id is learned another way. */
let stoppedAtSignin: number | null = null;
/** A check ended without an id while none was known, and the page went on loading data anyway. */
let askedWithoutKnown = false;
/** Registered by the store: starts the page afresh for a first id that arrives late. */
let unknownHandler: (() => void) | null = null;

export function setUnknownWebSessionHandler(fn: (() => void) | null): void {
  unknownHandler = fn;
}

/** Starts the page afresh for a first id that arrives late, through the registered handler. */
export function startFreshForUnknownWebSession(): void {
  unknownHandler?.();
}

/** The sign-in this page loaded under, once one has been seen. */
export function webSessionId(): string | null {
  return known ?? null;
}

/**
 * Records a session id from a token trade. Returns "changed" when it differs
 * from the one this page loaded under, "first" when it is the first one seen,
 * "unknown" when it is the first one seen after the page loaded data without
 * knowing its sign-in, and "same" otherwise (including when the trade said
 * nothing). The first id is recorded before "unknown" is returned, so a late
 * first id starts the page afresh at most once per page.
 */
export function noteWebSession(next: string | null | undefined): "changed" | "first" | "unknown" | "same" {
  if (!next) return "same";
  if (known === undefined) {
    known = next;
    if (askedWithoutKnown) {
      askedWithoutKnown = false;
      return "unknown";
    }
    return "first";
  }
  return known === next ? "same" : "changed";
}

export function webSessionChanged(previous: string | null, next: string | null): boolean {
  return Boolean(previous && next && previous !== next);
}

/** Reloads the page and never settles, so no caller acts on a token for another sign-in. */
export function reloadAndHang(): Promise<never> {
  // Stop requests, timers and queued input as for a sign-in in this window,
  // before the page goes away.
  beginSignin();
  if (typeof location !== "undefined") location.reload();
  return new Promise<never>(() => {});
}

/** How long a sign-in check may take before it counts as could-not-be-checked. */
export const WEB_SESSION_CHECK_MS = 3_000;

/**
 * Asks the page's own Quark Cloud what sign-in its cookie belongs to now.
 * Returns true only when the page is reloading for a different one. A failed,
 * unreachable or too slow check changes nothing, and the first answer just
 * records the sign-in this page loaded under. Calls made for load, connect,
 * a reconnect or a token trade share one running ask. A call marked as a
 * reason to look (`event: true`, from focus, visibility or online) that meets
 * a running ask does not take that ask's answer, which began before the
 * reason: once the running ask ends, exactly one more ask runs for every
 * reason that came meanwhile, and the caller waits for that later answer. A
 * reason that comes while the follow-up ask runs gets one more after it. A
 * first ask that reloads the page, stops asking (a 404 or a 401 with no id
 * known) or starts the page afresh leaves no follow-up, and a reason from
 * before a new sign-in began does not act on the new one. A 401 once an id
 * is known counts as the sign-in ending: the page reloads. A first id
 * arriving after data was loaded without one starts the page afresh, and a
 * 401 after such data does the same. A 401 with no id known and no data
 * loaded without one stops asking until a new sign-in begins; a 404 before
 * any id is known stops asking for the rest of the page's life while no id
 * is known. Once an id is known, by a check or by a token trade, the check
 * always asks again.
 */
export function checkWebSession(opts: { event?: boolean } = {}): Promise<boolean> {
  if (!isHostedPage()) return Promise.resolve(false);
  if (known !== undefined) {
    // An id learned another way ends both pauses: a later change is noticed.
    noEndpoint = false;
    stoppedAtSignin = null;
  } else {
    if (noEndpoint) return Promise.resolve(false);
    if (stoppedAtSignin !== null) {
      if (currentSignin() === stoppedAtSignin) return Promise.resolve(false);
      stoppedAtSignin = null;
    }
  }
  if (checking) {
    if (!opts.event) return checking;
    // The running ask began before this reason, so its answer may predate the
    // change the reason is about. Queue exactly one follow-up for all reasons
    // that arrive while it runs, and wait for that follow-up's answer.
    // The latest event's sign-in: an event after a new sign-in began
    // belongs to the new sign-in, not to the one the first event saw.
    pendingEventSignin = currentSignin();
    return new Promise<boolean>((resolve) => { pendingEventWaiters.push(resolve); });
  }
  return launchWebSessionAsk();
}

function launchWebSessionAsk(): Promise<boolean> {
  // The counter as of this ask: a new sign-in begun while the ask is under
  // way must not be stopped by this ask's answer.
  const askedAt = currentSignin();
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), WEB_SESSION_CHECK_MS);
  // Set when this ask already acted on the sign-in (reloading, starting
  // afresh, or stopping asking): a queued reason then needs no follow-up.
  let suppressFollowup = false;
  let tracked!: Promise<boolean>;
  let ask!: Promise<boolean>;
  ask = (async (): Promise<boolean> => {
    try {
      let inner: ReturnType<typeof setTimeout> | undefined;
      const r = await Promise.race([
        fetch("/v1/auth/web/session", { method: "POST", credentials: "same-origin", signal: ctl.signal }),
        new Promise<Response>((_, reject) => { inner = setTimeout(() => reject(new Error("sign-in check took too long")), WEB_SESSION_CHECK_MS); }),
      ]);
      if (inner) clearTimeout(inner);
      if (r.status === 404) {
        if (known === undefined) { noEndpoint = true; suppressFollowup = true; }
        return false;
      }
      if (r.status === 401) {
        if (known !== undefined) { await reloadAndHang(); return true; }
        if (askedWithoutKnown) {
          askedWithoutKnown = false;
          suppressFollowup = true;
          // The fresh start's own check must be able to ask again.
          if (checking === tracked) checking = null;
          startFreshForUnknownWebSession();
          return false;
        }
        stoppedAtSignin = askedAt;
        suppressFollowup = true;
        return false;
      }
      if (!r.ok) {
        if (known === undefined) askedWithoutKnown = true;
        return false;
      }
      const v = (await r.json().catch(() => null)) as { session?: string | null } | null;
      if (known === undefined && !v?.session) askedWithoutKnown = true;
      const seen = noteWebSession(v?.session ?? null);
      if (seen === "changed") {
        await reloadAndHang();
        return true;
      }
      if (seen === "unknown") {
        // The fresh start's own check must be able to ask again, and this
        // ask settles rather than waiting on the new start.
        suppressFollowup = true;
        if (checking === tracked) checking = null;
        startFreshForUnknownWebSession();
        return false;
      }
      return false;
    } catch {
      if (known === undefined) askedWithoutKnown = true;
      return false;
    }
  })();
  tracked = ask.finally(() => { clearTimeout(timer); if (checking === tracked) checking = null; });
  checking = tracked;
  tracked.then((reloaded) => {
    if (pendingEventSignin === null) return;
    const waiters = pendingEventWaiters;
    pendingEventWaiters = [];
    const fromSignin = pendingEventSignin;
    pendingEventSignin = null;
    if (suppressFollowup || currentSignin() !== fromSignin) {
      waiters.forEach((resolve) => resolve(reloaded));
      return;
    }
    // Exactly one follow-up for every reason that came while this ask ran.
    // Its own settlement queues a further follow-up if a reason came then.
    // Go through checkWebSession: an ask started in the gap since this one
    // ended began after the events, so join it instead of running beside it.
    checkWebSession().then(
      (followupReloaded) => waiters.forEach((resolve) => resolve(followupReloaded)),
      () => waiters.forEach((resolve) => resolve(false)),
    );
  }, () => {
    // A rejected ask still releases its queued reasons with its own answer.
    if (pendingEventSignin === null) return;
    const waiters = pendingEventWaiters;
    pendingEventWaiters = [];
    pendingEventSignin = null;
    waiters.forEach((resolve) => resolve(false));
  });
  return tracked;
}

/**
 * Records the sign-in at load. Focus, visibility and online are the store's
 * `watchStream`, which checks before it looks again, so no check goes out
 * while the page is idle. One start checks twice: before its first health
 * ask and before the stream; a reconnect checks before it looks again.
 * Hosted pages only.
 */
export function watchWebSession(): void {
  if (watching || !isHostedPage()) return;
  watching = true;
  void checkWebSession();
}

/** For tests only: forgets the recorded sign-in and the watcher. */
export function resetWebSessionForTests(): void {
  known = undefined;
  checking = null;
  pendingEventSignin = null;
  pendingEventWaiters = [];
  watching = false;
  noEndpoint = false;
  stoppedAtSignin = null;
  askedWithoutKnown = false;
  unknownHandler = null;
}
