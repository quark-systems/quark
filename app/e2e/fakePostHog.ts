import { createServer, type Server } from "node:http";
import zlib from "node:zlib";
import type { Page } from "@playwright/test";

/** A fake PostHog host for tests: records every request, unpacks compressed bodies
 *  (posthog-js gzips, and an event's `data` is base64 inside), and answers config/flags
 *  the way the real service does with session recording switched ON — so a test that sees
 *  no replay proves the client turned it off, not the server. Nothing here ever contacts
 *  a real PostHog host; specs must also block `posthog.com`. */
export interface RecordedRequest { path: string; body: string; raw: string; }

/** One captured event, in any of the shapes posthog-js sends. */
export interface CaptureEvent { timestamp?: string; event?: string; properties?: Record<string, unknown>; [key: string]: unknown }

/**
 * The events in a capture body: a `{ batch: [...] }` object, a plain list, or
 * a single event. A body that cannot be read throws, so a capture that went
 * unseen fails the test instead of passing silently.
 */
export function eventsOf(body: string): CaptureEvent[] {
  let parsed: unknown;
  try { parsed = JSON.parse(body); } catch { throw new Error(`fake PostHog: capture body is not JSON: ${body.slice(0, 80)}`); }
  if (Array.isArray(parsed)) return parsed as CaptureEvent[];
  if (parsed && typeof parsed === "object") {
    const batch = (parsed as { batch?: unknown }).batch;
    if (Array.isArray(batch)) return batch as CaptureEvent[];
    return [parsed as CaptureEvent];
  }
  throw new Error(`fake PostHog: capture body is neither a batch, a list nor an event: ${body.slice(0, 80)}`);
}
export interface FakePostHog { url: string; requests: RecordedRequest[]; refused: string[]; close: () => Promise<void>; text: () => string; allText: () => string; }

export async function startFakePostHog(options?: { elementsChainAsString?: boolean }): Promise<FakePostHog> {
  const requests: RecordedRequest[] = [];
  const refused: string[] = [];
  const config = JSON.stringify({
    ...(options?.elementsChainAsString ? { elementsChainAsString: true } : {}),
    sessionRecording: { endpoint: "/s/", recorderVersion: "v2", sampleRate: null },
    autocapture_opt_out: false, heatmaps: { captureMode: "all", urlAllowlistEnforced: true, urlAllowlist: [] }, captureDeadClicks: true,
    autocaptureExceptions: true, capturePerformance: { web_vitals: true, network_timing: true },
    featureFlags: {}, supportedCompression: ["gzip-js"],
    conversations: true, logs: { captureConsoleLogs: true },
  });
  const server: Server = createServer((req, res) => {
    res.setHeader("access-control-allow-origin", "*");
    res.setHeader("access-control-allow-methods", "*");
    res.setHeader("access-control-allow-headers", "*");
    res.setHeader("access-control-allow-private-network", "true");
    if (req.method === "OPTIONS") return res.end();
    if (req.url?.split("?")[0] === "/referrer") {
      res.setHeader("content-type", "text/html");
      return res.end("<!doctype html><title>referrer</title><p>referrer</p>");
    }
    const chunks: Buffer[] = [];
    req.on("data", (c) => chunks.push(c as Buffer));
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      let body = Buffer.concat(chunks);
      try { body = zlib.gunzipSync(body); } catch { /* plain */ }
      let text = body.toString("utf8");
      try {
        const m = /(?:^|&)data=([^&]*)/.exec(text);
        if (m) text = Buffer.from(decodeURIComponent(m[1]), "base64").toString("utf8");
      } catch { /* keep raw */ }
      // Like the real service: an event without a non-empty token and
      // distinct_id is refused, not received. Only capture requests carry
      // events; config and flags requests are recorded as before.
      if ((req.url ?? "").startsWith("/e/")) {
        try {
          const bad = eventsOf(text).find((ev) => typeof ev?.properties?.token !== "string" || !ev.properties.token
            || typeof ev?.properties?.distinct_id !== "string" || !ev.properties.distinct_id);
          if (bad) {
            refused.push(`event "${bad.event ?? "?"}" refused: missing a non-empty token or distinct_id`);
            return res.end(config);
          }
        } catch (e) {
          refused.push(`capture body unreadable: ${e instanceof Error ? e.message : String(e)}`);
          return res.end(config);
        }
      }
      requests.push({ path: req.url ?? "", body: text, raw });
      res.setHeader("content-type", "application/json");
      res.end(config);
    });
  });
  // Only the test-only port range, never the app's own ports.
  for (let port = 7500; port <= 7519; port++) {
    const ok = await new Promise<boolean>((r) => { server.once("error", () => r(false)); server.listen(port, "127.0.0.1", () => r(true)); });
    if (ok) break;
    if (port === 7519) throw new Error("no free port in 7500-7519");
  }
  const port = (server.address() as { port: number }).port;
  return {
    url: `http://127.0.0.1:${port}`,
    requests,
    refused,
    text: () => requests.map((r) => r.body).join("\n"),
    allText: () => requests.map((r) => `${r.path}\n${r.raw}\n${r.body}`).join("\n"),
    // A refused event fails the test even if nothing waited for it after:
    // specs end with close(), so no spec can miss a refusal. The server
    // stops either way.
    close: async () => {
      const reason = refused.length ? `the fake host refused an event: ${refused[0]}` : undefined;
      await new Promise<void>((r) => server.close(() => r()));
      if (reason) throw new Error(reason);
    },
  };
}

export type TelemetryLevel = "off" | "usage" | "content";

export function presentAsRealBrowser(page: Page) {
  return page.addInitScript(() => {
    Object.defineProperty(navigator, "webdriver", { get: () => false });
    Object.defineProperty(navigator, "userAgentData", {
      get: () => ({
        brands: [{ brand: "Google Chrome", version: "140" }, { brand: "Chromium", version: "140" }, { brand: "Not-A.Brand", version: "24" }],
        mobile: false, platform: "Linux",
        getHighEntropyValues: async () => ({ architecture: "", bitness: "", mobile: false, model: "", platform: "Linux", platformVersion: "", uaFullVersion: "140.0.0.0", wow64: false }),
      }),
    });
  });
}

/** Turn telemetry on through the mock daemon's status, pointing at the fake host, and
 *  fail (by aborting) on any request to a real PostHog host. */
export async function enableTelemetry(page: Page, fake: FakePostHog, level: TelemetryLevel) {
  await presentAsRealBrowser(page);
  await page.route("**/*posthog.com/**", (route) => route.abort());
  await page.route("**/v1/telemetry", (route) => {
    const body = { level, effective: level, limit: null, host: fake.url, install_id: "install-test-1", key: "phc_test_key" };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });
}

/** One telemetry state shared by GET and PATCH: the app's own PATCH changes it, so a
 *  level picked on the Privacy screen takes effect without reloading the page. */
export async function installTelemetryState(page: Page, fake: FakePostHog, initial: TelemetryLevel) {
  const state = { level: initial as TelemetryLevel };
  await presentAsRealBrowser(page);
  await page.route("**/*posthog.com/**", (route) => route.abort());
  await page.route("**/v1/telemetry", (route) => {
    if (route.request().method() === "PATCH") {
      try { const b = route.request().postDataJSON() as { level?: TelemetryLevel }; if (b.level) state.level = b.level; } catch { /* keep state */ }
    }
    const body = { level: state.level, effective: state.level, limit: null, host: fake.url, install_id: "install-test-1", key: "phc_test_key" };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });
  return state;
}

/** How many times a needle appears in the unpacked bodies. */
export function countText(fake: FakePostHog, needle: string): number {
  return fake.text().split(needle).length - 1;
}

/** Wait until a needle appears at least `atLeast` times in the unpacked bodies. */
export async function waitForText(fake: FakePostHog, needle: string, atLeast = 1) {
  const start = Date.now();
  while (countText(fake, needle) < atLeast) {
    if (fake.refused.length) throw new Error(`the fake host refused an event: ${fake.refused[0]}`);
    if (Date.now() - start > 15_000) throw new Error(`"${needle}" did not appear ${atLeast} time(s) in the fake host's bodies`);
    await new Promise((r) => setTimeout(r, 250));
  }
}

const escapeRegExp = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** How many unpacked events of a kind the fake host has received. */
export function eventCount(fake: FakePostHog, event: string): number {
  return (fake.text().match(new RegExp(`"event":"${escapeRegExp(event)}"`, "g")) ?? []).length;
}

/** Wait until a real event of a kind reaches the fake host — not merely any request
 *  (config and flags requests carry no events). Posthog-js batches events, so this
 *  waits out the batch interval. */
export async function waitForEvent(fake: FakePostHog, event: string, atLeast = 1) {
  const start = Date.now();
  while (eventCount(fake, event) < atLeast) {
    if (fake.refused.length) throw new Error(`the fake host refused an event: ${fake.refused[0]}`);
    if (Date.now() - start > 15_000) throw new Error(`no ${event} event reached the fake host`);
    await new Promise((r) => setTimeout(r, 250));
  }
}

/** The first flags request, by path (requests[0] may be the config request). */
export async function waitForFlagsRequest(fake: FakePostHog): Promise<RecordedRequest> {
  const start = Date.now();
  while (true) {
    const r = fake.requests.find((r) => /flags|decide/.test(r.path));
    if (r) return r;
    if (Date.now() - start > 15_000) throw new Error("no flags request reached the fake host");
    await new Promise((res) => setTimeout(res, 250));
  }
}
