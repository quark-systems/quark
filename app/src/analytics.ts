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

const URL_TOKEN = /(https?:\/\/[^\s"'<>\])}]+|\/v1\/[^\s"'<>\])}]*|#\/[^\s"'<>\])}]*)/g;

/** One address token (a full URL, an API path or a hash route) as its pattern: no ids, no query. */
function addressPattern(token: string): string {
  if (/^https?:\/\//i.test(token)) return urlPattern(token);
  if (token.startsWith("#/")) return routePattern(token);
  return apiPattern(token);
}

/** Clean one string: whole addresses become patterns, and addresses inside longer text (an
 *  exception's message or stack, a link address in click data) are cleaned in place. */
function cleanString(s: string): string {
  if (typeof s !== "string") return s;
  const trimmed = s.trim();
  if (/^https?:\/\//i.test(trimmed) || trimmed.startsWith("#/") || trimmed.startsWith("/")) return addressPattern(trimmed);
  return s.replace(URL_TOKEN, (m) => addressPattern(m));
}

/** Clean a property key: heatmap data is keyed by address, so keys go through the same cleaning. */
function cleanKey(k: string, v: unknown): string {
  if (/(_url|_pathname)$/.test(k) || k === "$referrer" || k === "$initial_referrer" || k === "$el_link" || k === "$el_href") {
    if (typeof v === "string") return k; // key itself is a name; the value is cleaned below
    return cleanString(k);
  }
  if (/^https?:\/\//i.test(k) || k.startsWith("#/") || k.startsWith("/v1/")) return addressPattern(k);
  return k;
}

/** Clean one value in place: strings, arrays and nested objects ($set, $set_once, heatmap data…). */
function cleanValue(v: unknown): unknown {
  if (typeof v === "string") return cleanString(v);
  if (Array.isArray(v)) return v.map(cleanValue);
  if (v && typeof v === "object") {
    for (const k of Object.keys(v as Record<string, unknown>)) {
      const cleanedKey = cleanKey(k, (v as Record<string, unknown>)[k]);
      const cleaned = cleanValue((v as Record<string, unknown>)[k]);
      if (cleanedKey !== k) { delete (v as Record<string, unknown>)[k]; (v as Record<string, unknown>)[cleanedKey] = cleaned; }
      else (v as Record<string, unknown>)[k] = cleaned;
    }
  }
  return v;
}

/** Every address in an event, at any depth, becomes its pattern: properties, $set/$set_once
 *  and heatmap data alike. This runs in `before_send` over the whole event, so a new
 *  address-bearing field is covered by default. (The flags request's initial person
 *  properties never reach before_send; those are replaced at init, below.) */
export function sanitizeEvent<T extends object>(e: T & Record<string, any>, l: TelemetryLevel = level): T {
  if (!e) return e;
  const walk = (obj: Record<string, any>) => {
    for (const k of Object.keys(obj)) {
      if (k === "$title" && l !== "content") { delete obj[k]; continue; }
      const cleanedKey = cleanKey(k, obj[k]);
      const cleaned = cleanValue(obj[k]);
      if (cleanedKey !== k) { delete obj[k]; obj[cleanedKey] = cleaned; } else obj[k] = cleaned;
      if (cleaned && typeof cleaned === "object" && !Array.isArray(cleaned)) walk(cleaned as Record<string, any>);
    }
  };
  walk(e as Record<string, any>);
  return e;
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

/** A page address with its ids hidden: the path as an API pattern, the hash as a route pattern. */
export function urlPattern(u: string): string {
  let url: URL;
  try { url = new URL(u); } catch { return u; }
  return `${url.protocol}//${url.host}` + apiPattern(url.pathname) + (url.hash ? routePattern(url.hash) : "");
}

/** Whether telemetry can be sent at all: this build carries a key, or the Quark Cloud it runs on
 * was deployed with one. Without either it is off and not shown anywhere. */
export function canSend(status: TelemetryStatus | null): boolean {
  return !!(KEY || status?.key);
}

/** Clean every address in posthog-js's stored values (first address, session props…),
 *  at any depth, before it starts and again after its first capture. One walk over the
 *  stored JSON: any string that is an address becomes its pattern, no field names. */
function cleanStoredAddresses() {
  try {
    const clean = (v: any): any => {
      if (typeof v === "string") return /^https?:\/\//i.test(v) || v.startsWith("#/") || v.startsWith("/v1/") ? urlPattern(v) : v;
      if (Array.isArray(v)) return v.map(clean);
      if (v && typeof v === "object") for (const k of Object.keys(v)) v[k] = clean(v[k]);
      return v;
    };
    for (const store of [localStorage, sessionStorage]) {
      for (let i = 0; i < store.length; i++) {
        const key = store.key(i);
        if (!key?.startsWith("ph_")) continue;
        const raw = store.getItem(key);
        if (!raw) continue;
        try {
          const before = raw;
          const parsed = clean(JSON.parse(raw));
          const after = JSON.stringify(parsed);
          if (after !== before) store.setItem(key, after);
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
      disable_capture_url_hashes: true,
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
  return bare
    .split("/")
    .map((s, i) => (i === 0 || s === "" || /^(v\d+|[a-z][a-z.-]{0,23})$/.test(s) ? s : ":id"))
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
