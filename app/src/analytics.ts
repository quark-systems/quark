// Product analytics in the app, sent to PostHog only at the level the person chose in quarkd
// (docs/configuration/telemetry.md). Off: posthog-js is never started. Usage: autocapture with
// element text masked, heatmaps, web vitals, exceptions, surveys and feature flags. Content: the
// same with text shown. Session replay is off at both levels. Values shown once (a secret, a
// one-time link or a sign-in code) carry `ph-no-capture` and are left out of click capture.
//
// The bundle that never loads external scripts is used, so the app's CSP (script-src 'self')
// holds. Release builds set VITE_POSTHOG_KEY; on Quark Cloud the key it was deployed with comes from
// quarkd's status. With neither, nothing is sent and telemetry isn't shown.
import type { PostHog } from "posthog-js";
import type { TelemetryLevel, TelemetryStatus } from "./api";
import { observeActions } from "./api/client";
import { parseRoute, ROUTES } from "./nav";

const KEY: string | undefined = (import.meta.env.VITE_POSTHOG_KEY as string | undefined) || undefined;

/** Attributes that can hold names, paths or text the person wrote: never sent at `usage`. */
const ATTRS_HELD_BACK = ["aria-label", "title", "href", "value", "placeholder", "alt", "src", "data-value", "data-name"];

/** Whether this build can send at all: release builds carry a key, builds from source don't. */
export const HAS_KEY = !!KEY;

let posthog: PostHog | null = null;
let started = false;
let level: TelemetryLevel = "off";
// Applied in order: loading the library is async, and a later status must not overtake an earlier one.
let chain: Promise<void> = Promise.resolve();

/** A hash like `#/p/prj_123/work` as its route pattern (`#/p/:project/work`): no ids, no names. */
export function routePattern(hash: string): string {
  const r = parseRoute(hash);
  return "#/" + ROUTES[r.name];
}

const SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i;
const URL_TOKEN = /[a-z][a-z0-9+.-]*:\/\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))+|\/v1\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))*|#\/(?:[^\s",<>]|,(?![a-z][a-z0-9+.-]*:\/\/))+/gi;

/** Hosts whose name (and port) may be sent: the person's own machine and the app's own. */
const LOCAL_HOSTS = new Set(["localhost", "127.0.0.1", "::1", "tauri.localhost"]);

/** Whether a bare host (with or without a port) is one of the person's own. */
function isLocalHost(host: string): boolean {
  const bare = host.startsWith("[") ? (host.slice(1).split("]")[0] ?? "") : host.split(":")[0] ?? "";
  return LOCAL_HOSTS.has(bare.toLowerCase());
}

/** A key that is itself an address (a heatmap key, for example) is cleaned; any other key is left. */
const isAddressKey = (k: string) => SCHEME.test(k) || k.startsWith("#/") || k.startsWith("/v1/");

/** One address token (any scheme's URL, an API path or a hash route) as its pattern:
 *  no ids, no query. A built file (`/assets/<file>.js` or `.css`) keeps its file, line and
 *  column, so exception reports still point at the code. */
function addressPattern(token: string): string {
  if (SCHEME.test(token)) {
    const asset = /^([a-z][a-z0-9+.-]*:\/\/[^\s"'<>\])}]*?\/assets\/[^/]*\.(?:js|css))(?::(\d+))(?::(\d+))?$/i.exec(token);
    if (asset) return urlPattern(asset[1]) + (asset[2] ? `:${asset[2]}${asset[3] ? `:${asset[3]}` : ""}` : "");
    return urlPattern(token);
  }
  if (token.startsWith("#/")) return routePattern(token);
  return apiPattern(token);
}

/** A token as its pattern, keeping a closing bracket or punctuation at the very end
 *  (a stack line's `)`, a sentence's `.`) back in the text around it. */
function patternWithSuffix(token: string): string {
  let core = token;
  let suffix = "";
  while (core.length > 1 && ")]}>'.,;:!?".includes(core[core.length - 1])) { suffix = core[core.length - 1] + suffix; core = core.slice(0, -1); }
  return addressPattern(core) + suffix;
}

/** Clean one string: whole addresses become patterns, and addresses inside longer text (an
 *  exception's message or stack, a link address in click data) are cleaned in place. */
function cleanString(s: string): string {
  const trimmed = s.trim();
  // Two addresses joined by a comma are text, not one address: the comma ends the first.
  const joined = /,[a-z][a-z0-9+.-]*:\/\//i.test(trimmed);
  if (!joined && !/\s/.test(trimmed) && (SCHEME.test(trimmed) || trimmed.startsWith("#/") || trimmed.startsWith("/"))) return patternWithSuffix(trimmed);
  return s.replace(URL_TOKEN, (m) => patternWithSuffix(m));
}

/** A bare host field (`$host`, `$referring_domain`, and their `$initial_` and
 *  `$session_entry_` forms): a host cannot be told from a word, so these are the one
 *  place a check on property names is right. */
function isHostProperty(k: string): boolean {
  let base = k;
  for (const prefix of ["$initial_", "$session_entry_"]) if (base.startsWith(prefix)) base = base.slice(prefix.length);
  return base === "$host" || base === "host" || base === "$referring_domain" || base === "referring_domain";
}

/** A bare host: kept (with its port) only for the person's own, otherwise one fixed word. */
function cleanHost(v: string): string {
  if (v === "$direct") return v;
  let host = v;
  if (SCHEME.test(v)) { try { host = new URL(v).host; } catch { return "self-hosted"; } }
  else host = v.split(/[/?#]/)[0] ?? "";
  if (!host) return "self-hosted";
  return isLocalHost(host) ? host : "self-hosted";
}

/** The one walk, for events and for stored values alike: every address string and every
 *  address key, at any depth, becomes its pattern. Keys that collapse to the same pattern
 *  (two heatmap keys) keep each other's data, joined. */
function cleanWalk(v: any, dropTitle: boolean): any {
  if (typeof v === "string") return cleanString(v);
  if (Array.isArray(v)) { for (let i = 0; i < v.length; i++) v[i] = cleanWalk(v[i], dropTitle); return v; }
  if (v && typeof v === "object") {
    for (const k of Object.keys(v)) {
      if (k === "$title" && dropTitle) { delete v[k]; continue; }
      const nk = isAddressKey(k) ? addressPattern(k) : k;
      const nv = isHostProperty(k) && typeof v[k] === "string" ? cleanHost(v[k]) : cleanWalk(v[k], dropTitle);
      if (nk === k) { v[k] = nv; continue; }
      if (nk in v) {
        const ex = v[nk];
        v[nk] = Array.isArray(ex) && Array.isArray(nv) ? [...ex, ...nv] : Array.isArray(ex) ? [...ex, nv] : Array.isArray(nv) ? [ex, ...nv] : [ex, nv];
      } else v[nk] = nv;
      delete v[k];
    }
  }
  return v;
}

/** At `usage`, an automatic error event keeps its type and stack but not its message:
 *  messages name file paths and ids. `$exception_list[].value`, `$exception_message`,
 *  `$exception_values` and the text in `$exception_steps` go; at `content` they stay. */
function scrubExceptionText(v: any, inException: boolean): any {
  if (Array.isArray(v)) return v.map((x) => scrubExceptionText(x, inException));
  if (!v || typeof v !== "object") return v;
  for (const k of Object.keys(v)) {
    if (k === "$exception_message" || k === "$exception_values" || k === "$sentry_exception_message") { delete v[k]; continue; }
    if (k === "$exception_steps") { stripText(v[k]); continue; }
    const child = inException || k === "$exception_list" || k === "$sentry_exception";
    if (child && k === "value") { delete v[k]; continue; }
    scrubExceptionText(v[k], child);
  }
  return v;
}

/** Remove every string value in a value (exception steps are breadcrumbs: keep their
 *  shape, timestamps and counts, not their text). */
function stripText(v: any): void {
  if (Array.isArray(v)) { for (let i = v.length - 1; i >= 0; i--) { if (typeof v[i] === "string") v.splice(i, 1); else stripText(v[i]); } return; }
  if (!v || typeof v !== "object") return;
  for (const k of Object.keys(v)) { if (typeof v[k] === "string") delete v[k]; else stripText(v[k]); }
}

/** Every address in an event, at any depth, becomes its pattern: properties, $set/$set_once
 *  and heatmap data alike. This runs in `before_send` over the whole event, so a new
 *  address-bearing field is covered by default. (The flags request's initial person
 *  properties never reach before_send; those are replaced at init, below.) */
export function sanitizeEvent<T extends object>(e: T & Record<string, any>, l: TelemetryLevel = level): T {
  if (!e) return e;
  const cleaned = cleanWalk(e, l !== "content");
  return (l !== "content" ? scrubExceptionText(cleaned, false) : cleaned) as T;
}

function config(l: TelemetryLevel) {
  const content = l === "content";
  return {
    mask_all_text: !content,
    mask_all_element_attributes: false,
    autocapture: { element_attribute_ignorelist: content ? [] : ATTRS_HELD_BACK },
  };
}

/** Starts, changes or stops analytics to match quarkd's telemetry status. The library is only
 * loaded once a level above off is in effect. */
export function applyTelemetry(status: TelemetryStatus | null, who?: Who) {
  chain = chain.then(() => apply(status, who)).catch((e) => console.warn("analytics", e));
}

/** A Quark Cloud person, for the console: events are theirs, grouped under the org (ids only). */
export interface Who { surface: string; user: string; org: string }

/** A page address with its ids hidden: the path as an API pattern, the hash as a route pattern.
 *  The host (with its port) is kept only for the person's own machine and the app's own;
 *  every other host becomes `self-hosted`. An address that does not parse is not sent at all. */
export function urlPattern(u: string): string {
  let url: URL;
  try { url = new URL(u); } catch { return "self-hosted"; }
  const path = /^\/assets\/[^/]*\.(?:js|css)$/i.test(url.pathname) ? url.pathname : apiPattern(url.pathname);
  return `${url.protocol}//${isLocalHost(url.host) ? url.host : "self-hosted"}` + path + (url.hash ? routePattern(url.hash) : "");
}

/** Whether telemetry can be sent at all: this build carries a key, or the Quark Cloud it runs on
 * was deployed with one. Without either it is off and not shown anywhere. */
export function canSend(status: TelemetryStatus | null): boolean {
  return !!(KEY || status?.key);
}

/** Clean every address in posthog-js's stored values (first address, session props…),
 *  at any depth, before it starts and again after its first capture. The same walk as
 *  events: any address string or address key becomes its pattern, no field names. */
function cleanStoredAddresses() {
  try {
    for (const store of [localStorage, sessionStorage]) {
      for (let i = 0; i < store.length; i++) {
        const key = store.key(i);
        if (!key?.startsWith("ph_")) continue;
        const raw = store.getItem(key);
        if (!raw) continue;
        try {
          const after = JSON.stringify(cleanWalk(JSON.parse(raw), false));
          if (after !== raw) store.setItem(key, after);
        } catch { /* not JSON: leave it */ }
      }
    }
  } catch { /* storage unavailable: init still replaces the first address below */ }
}

async function apply(status: TelemetryStatus | null, who?: Who) {
  const key = KEY || status?.key || undefined;
  const next: TelemetryLevel = key && status ? status.effective : "off";
  if (next !== "off" && who && posthog && started) {
    posthog.identify(who.user);
    posthog.group("org", who.org);
  }
  if (next === level) return;
  level = next;
  if (next === "off") {
    if (started && posthog) posthog.opt_out_capturing();
    return;
  }
  // An older version may have stored an address uncleaned. Clean it before the
  // library starts, so even its first flags request cannot carry it.
  cleanStoredAddresses();
  if (!posthog) posthog = (await import("posthog-js/no-external")).default as unknown as PostHog;
  if (!started) {
    started = true;
    posthog.init(key!, {
      api_host: status!.host,
      ...config(next),
      // One id for the install, shared with quarkd's events (no person profile for it), or the
      // Quark Cloud person in the console.
      bootstrap: { distinctID: who?.user ?? status!.install_id },
      person_profiles: "identified_only",
      persistence: "localStorage",
      capture_pageview: false,
      capture_pageleave: false,
      capture_exceptions: true,
      capture_performance: true,
      capture_dead_clicks: true,
      enable_heatmaps: true,
      disable_surveys: false,
      disable_session_recording: true,
      mask_personal_data_properties: true,
      before_send: (e) => sanitizeEvent(e),
    });
    // The flags request is built from the initial person properties posthog-js stores at
    // init, and it never passes through before_send. Replace that stored address with its
    // pattern at once, so the flags request carries no ids or query values either.
    posthog.register({ $initial_person_info: { r: document.referrer ? urlPattern(document.referrer) : "$direct", u: urlPattern(location.href) } });
    posthog.register({ surface: who?.surface ?? "app", telemetry_level: next });
    if (who) { posthog.group("org", who.org); posthog.capture("$pageview"); } else screen(location.hash);
    // The first capture writes session properties from the current address; clean those too.
    // (Its save is debounced, so clean again once it has landed.)
    cleanStoredAddresses();
    setTimeout(cleanStoredAddresses, 1000);
    return;
  }
  posthog.opt_in_capturing();
  posthog.set_config(config(next));
  posthog.register({ telemetry_level: next });
}

/** Records the screen the person opened, by route pattern. */
export function screen(hash: string) {
  if (!started || !posthog || level === "off") return;
  posthog.capture("$pageview", { screen: parseRoute(hash).name });
}

/** A named product event from the app. Properties are counts and enums only, never text. */
export function track(event: string, properties?: Record<string, string | number | boolean>) {
  if (!started || !posthog || level === "off") return;
  posthog.capture(event, properties);
}

/**
 * An API path as a pattern: any segment that isn't a short lowercase word (an id, a name, a
 * number, an encoded value) becomes `:id`, and the query is dropped.
 * `/v1/projects/prj_1/tasks/tsk_2/messages?x=1` → `/v1/projects/:id/tasks/:id/messages`.
 */
export function apiPattern(path: string): string {
  const bare = path.split(/[?#]/)[0];
  const parts = bare.split("/");
  return parts
    .map((s, i) => {
      // A repository, memory or archived memory is always a name, even a short lowercase word.
      const named = i > 0 && (parts[i - 1] === "repos" || parts[i - 1] === "memories"
        || (parts[i - 2] === "memory" && parts[i - 1] === "archive"));
      return i === 0 || s === "" || (!named && /^(v\d+|[a-z][a-z.-]{0,23})$/.test(s)) ? s : ":id";
    })
    .join("/");
}

/**
 * One change the person made through the daemon's API (any call but a read), as `app_action`
 * with the method, route pattern and whether it worked. Shows which features are used, with no
 * ids, names or bodies.
 */
export function apiAction(method: string, path: string, ok: boolean) {
  if (!started || !posthog || level === "off") return;
  const m = method.toUpperCase();
  if (m === "GET" || m === "HEAD" || m === "OPTIONS") return;
  posthog.capture("app_action", { method: m, route: apiPattern(path), ok });
}

observeActions(apiAction);
