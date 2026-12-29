import { createServer, type Server } from "node:http";
import zlib from "node:zlib";
import type { Page } from "@playwright/test";

/** A fake PostHog host for tests: records every request, unpacks compressed bodies
 *  (posthog-js gzips, and an event's `data` is base64 inside), and answers config/flags
 *  the way the real service does with session recording switched ON — so a test that sees
 *  no replay proves the client turned it off, not the server. Nothing here ever contacts
 *  a real PostHog host; specs must also block `posthog.com`. */
export interface RecordedRequest { path: string; body: string; raw: string; }
export interface FakePostHog { url: string; requests: RecordedRequest[]; close: () => Promise<void>; text: () => string; allText: () => string; }

export async function startFakePostHog(): Promise<FakePostHog> {
  const requests: RecordedRequest[] = [];
  const config = JSON.stringify({
    sessionRecording: { endpoint: "/s/", recorderVersion: "v2", sampleRate: null },
    autocapture_opt_out: false, heatmaps: { captureMode: "all", urlAllowlistEnforced: true, urlAllowlist: [] }, captureDeadClicks: true,
    autocaptureExceptions: true, capturePerformance: { web_vitals: true, network_timing: true },
    featureFlags: {}, supportedCompression: ["gzip-js"],
  });
  const server: Server = createServer((req, res) => {
    res.setHeader("access-control-allow-origin", "*");
    res.setHeader("access-control-allow-methods", "*");
    res.setHeader("access-control-allow-headers", "*");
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
    text: () => requests.map((r) => r.body).join("\n"),
    allText: () => requests.map((r) => `${r.path}\n${r.raw}\n${r.body}`).join("\n"),
    close: () => new Promise<void>((r) => server.close(() => r())),
  };
}

/** Turn telemetry on through the mock daemon's status, pointing at the fake host, and
 *  fail (by aborting) on any request to a real PostHog host. */
export async function enableTelemetry(page: Page, fake: FakePostHog, level: "usage" | "content") {
  // Present as a real browser, not an automated one: no user-agent filter override in the app.
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "webdriver", { get: () => false });
    Object.defineProperty(navigator, "userAgentData", {
      get: () => ({
        brands: [{ brand: "Google Chrome", version: "140" }, { brand: "Chromium", version: "140" }, { brand: "Not-A.Brand", version: "24" }],
        mobile: false, platform: "Linux",
        getHighEntropyValues: async () => ({ architecture: "", bitness: "", mobile: false, model: "", platform: "Linux", platformVersion: "", uaFullVersion: "140.0.0.0", wow64: false }),
      }),
    });
  });
  await page.route("**/*posthog.com/**", (route) => route.abort());
  await page.route("**/v1/telemetry", (route) => {
    const body = { level, effective: level, limit: null, host: fake.url, install_id: "install-test-1", key: "phc_test_key" };
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  });
}

/** How many unpacked events of a kind the fake host has received. */
export function eventCount(fake: FakePostHog, event: string): number {
  return (fake.text().match(new RegExp(`"event":"${event.replace(/\$/g, "\\$")}"`, "g")) ?? []).length;
}

/** Wait until a real event of a kind reaches the fake host — not merely any request
 *  (config and flags requests carry no events). Posthog-js batches events, so this
 *  waits out the batch interval. */
export async function waitForEvent(fake: FakePostHog, event: string, atLeast = 1) {
  const start = Date.now();
  while (eventCount(fake, event) < atLeast) {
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
