// A browser page trades its cookie for a short token again and again. If the
// cookie now belongs to a different sign-in than the one this page loaded under,
// the page reloads and nothing from the last sign-in stays on screen. A first
// id arriving after the page already loaded data without one starts the page
// afresh in place instead, through the store's `start()`. Only the session's
// id is kept, never the cookie or a token.
//
// Two sources say what sign-in the cookie belongs to. A page behind Quark
// Cloud asks `POST /v1/auth/web/session`; a page served by a Quark itself,
// where devices sign in with a code, has no such route, so after its 404 the
// page asks `GET /v1/paired-devices` and keeps only the `id` of the entry
// marked `current`. Once the second source has answered, the first is not
// asked again on this page. Behind Quark Cloud the second source is never
// asked, including when the first route fails with a 5xx.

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
/** The second source answered once: the first is not asked again on this page. */
let usePaired = false;
/** The second source says this Quark signs nobody in with a code (409, 404, or a list with no current entry), seen before any id was known. */
let pairedDisabled = false;
/** The sign-in counter when `pairedDisabled` was set. Asking stays off until a new sign-in begins and moves the counter. */
let pairedDisabledAtSignin: number | null = null;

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

/** Whether this page is behind Quark Cloud: it is served at a `/dp/<id>/` base. Such a page's sign-in comes only from the session route, so a 404 there never switches to the paired-devices source (an older Quark Cloud may answer 404). */
function isCloudPage(): boolean {
  return typeof location !== "undefined" && /^\/dp\/[A-Za-z0-9_-]+\//.test(location.pathname ?? "");
}

/** How long a sign-in check may take before it counts as could-not-be-checked. */
export const WEB_SESSION_CHECK_MS = 3_000;

function markAskedWithoutKnown(): void {
  if (known === undefined) askedWithoutKnown = true;
}

/** Whether a check ended without an id and data went on loading anyway; consumes the mark. */
function takeAskedWithoutKnown(): boolean {
  const was = askedWithoutKnown;
  askedWithoutKnown = false;
  return was;
}

function disablePaired(askedAt: number): void {
  if (known === undefined) {
    pairedDisabled = true;
    pairedDisabledAtSignin = askedAt;
  }
}

/** The error code a refusal carried, or null when it carried none that could be read. */
async function refusalCode(r: Response): Promise<string | null> {
  const v = (await r.clone().json().catch(() => null)) as { error?: { code?: unknown } } | null;
  return typeof v?.error?.code === "string" ? v.error.code : null;
}

/**
 * Asks what sign-in this page's cookie belongs to now. Returns true only
 * when the page is reloading for a different one. A failed, unreachable or
 * too slow check changes nothing, and the first answer just records the
 * sign-in this page loaded under. Calls made for load, connect, a reconnect
 * or a token trade share one running ask. A call marked as a reason to look
 * (`event: true`, from focus, visibility or online) that meets a running
 * ask does not take that ask's answer, which began before the reason: once
 * the running ask ends, exactly one more ask runs for every reason that
 * came meanwhile, and the caller waits for that later answer. A reason that
 * comes while the follow-up ask runs gets one more after it. A first ask
 * that reloads the page, stops asking (a 404 behind Quark Cloud, a 401
 * with no id known, or a paired-devices answer that stops asking) or
 * starts the page afresh leaves no follow-up, and a reason from before a
 * new sign-in began does not act on the new one. A 401 once an id is known
 * counts as the sign-in ending: the page reloads. A first id arriving
 * after data was loaded without one starts the page afresh, and a 401
 * after such data does the same. A 401 with no id known and no data loaded
 * without one stops asking until a new sign-in begins. A 404 before any
 * id is known switches to the paired-devices source, except behind Quark
 * Cloud, where it stops asking; a 409, 404 or list with no current entry
 * on the paired source stops asking while no id is known. Once an id is
 * known, by a check or by a token trade, the check always asks again. The
 * sign-in counter is taken when the ask begins, so a new sign-in begun
 * while the ask is under way is not stopped by its answer.
 */
export function checkWebSession(opts: { event?: boolean } = {}): Promise<boolean> {
  if (!isHostedPage()) return Promise.resolve(false);
  if (known !== undefined) {
    // An id learned another way ends both pauses: a later change is noticed.
    noEndpoint = false;
    stoppedAtSignin = null;
    pairedDisabled = false;
    pairedDisabledAtSignin = null;
  } else {
    if (!usePaired && noEndpoint) return Promise.resolve(false);
    if (stoppedAtSignin !== null) {
      if (currentSignin() === stoppedAtSignin) return Promise.resolve(false);
      stoppedAtSignin = null;
    }
    if (pairedDisabled) {
      if (currentSignin() === pairedDisabledAtSignin) return Promise.resolve(false);
      pairedDisabled = false;
      pairedDisabledAtSignin = null;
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

  const fetchTimed = (url: string, init: RequestInit): Promise<Response> => {
    let inner: ReturnType<typeof setTimeout> | undefined;
    return Promise.race([
      fetch(url, { ...init, signal: ctl.signal }),
      new Promise<Response>((_, reject) => { inner = setTimeout(() => reject(new Error("sign-in check took too long")), WEB_SESSION_CHECK_MS); }),
    ]).finally(() => { if (inner) clearTimeout(inner); });
  };
  const askPaired = async (): Promise<boolean> => {
    let r: Response;
    try {
      r = await fetchTimed("/v1/paired-devices", { method: "GET", credentials: "same-origin", cache: "no-store" });
    } catch {
      markAskedWithoutKnown();
      return false;
    }
    if (r.status === 404) {
      disablePaired(askedAt); suppressFollowup = true;
      return false;
    }
    if (r.status === 409) {
      const code = await refusalCode(r);
      if (code !== null && code !== "pairing_off") { markAskedWithoutKnown(); return false; }
      disablePaired(askedAt); suppressFollowup = true;
      return false;
    }
    if (r.status === 401) {
      const code = await refusalCode(r);
      if (code !== "pairing_required" && code !== "device_signed_out") { markAskedWithoutKnown(); return false; }
      if (known !== undefined) { await reloadAndHang(); return true; }
      if (takeAskedWithoutKnown()) {
        // The fresh start's own check must be able to ask again.
        suppressFollowup = true;
        if (checking === tracked) checking = null;
        startFreshForUnknownWebSession();
        return false;
      }
      stoppedAtSignin = askedAt;
      suppressFollowup = true;
      return false;
    }
    if (!r.ok) {
      markAskedWithoutKnown();
      return false;
    }
    let v: unknown;
    try {
      v = await r.json();
    } catch {
      markAskedWithoutKnown();
      return false;
    }
    if (!Array.isArray(v)) { markAskedWithoutKnown(); return false; }
    const current = v.find((d) => (d as { current?: unknown } | null)?.current === true && typeof (d as { id?: unknown } | null)?.id === "string");
    if (!current) {
      // This Quark signs nobody in with a code for this browser to be one.
      disablePaired(askedAt); suppressFollowup = true;
      return false;
    }
    const seen = noteWebSession((current as { id: string }).id);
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
  };
  ask = (async (): Promise<boolean> => {
    if (usePaired) return askPaired();
    let r: Response;
    try {
      r = await fetchTimed("/v1/auth/web/session", { method: "POST", credentials: "same-origin" });
    } catch {
      markAskedWithoutKnown();
      return false;
    }
    if (r.status === 404) {
      if (known === undefined) {
        if (isCloudPage()) { noEndpoint = true; suppressFollowup = true; return false; }
        // This Quark has no session endpoint: the paired-devices list is
        // the source for the rest of this page.
        usePaired = true;
        return askPaired();
      }
      return false;
    }
    if (r.status === 401) {
      if (known !== undefined) { await reloadAndHang(); return true; }
      if (takeAskedWithoutKnown()) {
        // The fresh start's own check must be able to ask again.
        suppressFollowup = true;
        if (checking === tracked) checking = null;
        startFreshForUnknownWebSession();
        return false;
      }
      stoppedAtSignin = askedAt;
      suppressFollowup = true;
      return false;
    }
    if (!r.ok) {
      markAskedWithoutKnown();
      return false;
    }
    let v: { session?: string | null } | null;
    try {
      v = (await r.json()) as { session?: string | null } | null;
    } catch {
      markAskedWithoutKnown();
      return false;
    }
    if (known === undefined && !v?.session) markAskedWithoutKnown();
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
  usePaired = false;
  pairedDisabled = false;
  pairedDisabledAtSignin = null;
}
