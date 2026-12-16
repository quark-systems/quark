// Product analytics in the app, sent to PostHog only at the level the person chose in quarkd
// (docs/configuration/telemetry.md). Off: posthog-js is never started. Usage: autocapture with
// element text masked, session replay with all text and inputs masked and terminals and
// transcripts blocked, heatmaps, web vitals, exceptions, surveys and feature flags. Content: the
// same with text shown; password and key fields stay masked.
//
// The bundle that never loads external scripts is used, so the app's CSP (script-src 'self')
// holds. Release builds set VITE_POSTHOG_KEY; on Quark Cloud the key it was deployed with comes from
// quarkd's status. With neither, nothing is sent and telemetry isn't shown.
import type { PostHog } from "posthog-js";
import type { TelemetryLevel, TelemetryStatus } from "./api";
import { observeActions } from "./api/client";
import { parseRoute, ROUTES } from "./nav";

const KEY: string | undefined = (import.meta.env.VITE_POSTHOG_KEY as string | undefined) || undefined;

/** Parts of the screen that show code, terminals or agent transcripts: never recorded at `usage`. */
export const BLOCK_AT_USAGE = ".xterm, [data-testid=transcript], [data-testid=terminal], [data-testid=diff]";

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

function config(l: TelemetryLevel) {
  const content = l === "content";
  return {
    mask_all_text: !content,
    mask_all_element_attributes: false,
    autocapture: { element_attribute_ignorelist: content ? [] : ATTRS_HELD_BACK },
    session_recording: content
      ? { maskAllInputs: false, maskInputOptions: { password: true }, blockSelector: "[data-secret]" }
      : { maskAllInputs: true, maskTextSelector: "*", blockSelector: BLOCK_AT_USAGE },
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

async function apply(status: TelemetryStatus | null, who?: Who) {
  const key = KEY || status?.key || undefined;
  const next: TelemetryLevel = key && status ? status.effective : "off";
  if (next !== "off" && who && posthog && started) {
    posthog.identify(who.user);
    posthog.group("org", who.org);
  }
  if (next === level) return;
  const was = level;
  level = next;
  if (next === "off") {
    if (started && posthog) { posthog.stopSessionRecording(); posthog.opt_out_capturing(); }
    return;
  }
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
      disable_session_recording: false,
      before_send: (e) => {
        if (!e) return e;
        const p = e.properties ?? {};
        // Paths and hash routes carry ids; keep the screen, not which org or project.
        if (typeof p.$current_url === "string") p.$current_url = urlPattern(p.$current_url);
        if (typeof p.$pathname === "string") p.$pathname = apiPattern(p.$pathname);
        if (level !== "content") delete p.$title;
        return e;
      },
    });
    posthog.register({ surface: who?.surface ?? "app", telemetry_level: next });
    if (who) { posthog.group("org", who.org); posthog.capture("$pageview"); } else screen(location.hash);
    return;
  }
  posthog.opt_in_capturing();
  posthog.set_config(config(next));
  posthog.register({ telemetry_level: next });
  if (was !== "off") { posthog.stopSessionRecording(); }
  posthog.startSessionRecording();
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
