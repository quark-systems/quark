import { expect, test } from "@playwright/test";
import { enableTelemetry, eventCount, startFakePostHog, waitForEvent, waitForFlagsRequest, type FakePostHog } from "./fakePostHog";

test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

let fake: FakePostHog;
test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => { await fake.close(); });

for (const level of ["usage", "content"] as const) {
  test(`the app sends only what docs/configuration/telemetry.md says at ${level}`, async ({ page }) => {
    test.setTimeout(120_000);
    // Every request the page makes, and every script request separately:
    // scripts may only come from the app's own server, never from the
    // PostHog host (where posthog-js would get its extensions).
    const requested: string[] = [];
    const scripts: string[] = [];
    page.on("request", (r) => { requested.push(r.url()); if (r.resourceType() === "script") scripts.push(r.url()); });
    await enableTelemetry(page, fake, level);
    // The fake host answers every config request with dead clicks, web vitals
    // and heatmaps switched on. Capture the config response the app actually
    // receives, so "nothing arrives" below is not a missed fetch.
    let receivedConfig: Record<string, any> = {};
    await page.route("**/array/**/config", async (route) => {
      const res = await route.fetch();
      receivedConfig = await res.json() as Record<string, any>;
      await route.fulfill({ response: res, json: receivedConfig });
    });
    await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
    await waitForEvent(fake, "$pageview");
    expect(receivedConfig.captureDeadClicks).toBe(true);
    expect(receivedConfig.capturePerformance?.web_vitals).toBe(true);
    expect(receivedConfig.heatmaps).toBeTruthy();
    expect(receivedConfig.conversations).toBe(true);
    expect(receivedConfig.logs?.captureConsoleLogs).toBe(true);
    // The flags request itself arrives; no flag is ever looked up, so no
    // $flag_call_reported or $feature_flag_called event follows it.
    await waitForFlagsRequest(fake);

    await page.evaluate(() => {
      const b = document.createElement("button");
      b.id = "probe-btn"; b.type = "button"; b.textContent = "Probe button";
      b.style.cssText = "position:fixed;top:10px;left:10px;padding:20px;z-index:99999";
      document.body.appendChild(b);
      const d = document.createElement("div");
      d.id = "probe-dead"; d.textContent = "dead click target";
      d.style.cssText = "position:fixed;top:120px;left:10px;padding:20px;z-index:99999";
      document.body.appendChild(d);
    });
    const btn = await page.locator("#probe-btn").boundingBox();
    const dead = await page.locator("#probe-dead").boundingBox();
    expect(btn).not.toBeNull();
    expect(dead).not.toBeNull();

    // An ordinary click: $autocapture arrives.
    const beforeClick = eventCount(fake, "$autocapture");
    await page.mouse.click(btn!.x + 5, btn!.y + 5);
    await waitForEvent(fake, "$autocapture", beforeClick + 1);

    // A rage click (three rapid clicks on the same spot): $rageclick arrives.
    for (let i = 0; i < 3; i++) await page.mouse.click(btn!.x + 5, btn!.y + 5);
    await waitForEvent(fake, "$rageclick", 1);

    // A dead click on a plain element that changes nothing. The dead-click
    // code waits a second to see whether anything changed, so wait well past
    // that plus the batch interval: no $dead_click may arrive.
    await page.mouse.click(dead!.x + 5, dead!.y + 5);
    await page.waitForTimeout(5000);
    expect(eventCount(fake, "$dead_click")).toBe(0);

    // An exception: $exception arrives.
    await page.evaluate(() => { setTimeout(() => { throw new Error("probe exception ZZPROBE"); }, 0); });
    await waitForEvent(fake, "$exception", 1);

    // Heatmap clicks: $$heatmap arrives.
    for (let i = 0; i < 5; i++) {
      await page.mouse.move(200 + i * 40, 200 + i * 20);
      await page.mouse.click(btn!.x + 5, btn!.y + 5);
    }
    await waitForEvent(fake, "$$heatmap", 1);

    // Console output: the server's setting decides about console logs, and
    // this test is the protection — with captureConsoleLogs on in the server
    // config, nothing from the console may reach the fake host. (A different
    // marker from the exception's: at `content` the exception text is sent.)
    const MARKER = "ZZCONSOLELOG42";
    await page.evaluate((marker: string) => {
      console.log(marker); console.warn(marker); console.error(marker);
    }, MARKER);
    await page.waitForTimeout(5000);
    expect(fake.text()).not.toContain(MARKER);
    expect(fake.requests.some((r) => r.path.startsWith("/i/v1/logs"))).toBe(false);

    // Hide the page for certain: web vitals flush on `pagehide` /
    // `visibilitychange` to hidden, so override the visibility state and
    // dispatch both events, then check the page really reads as hidden.
    // Then give everything a last chance to arrive: no web-vitals event,
    // no survey event or request, and no feature-flag call event.
    const hidden = await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: false }));
      return document.visibilityState === "hidden" && document.hidden === true;
    });
    expect(hidden).toBe(true);
    await page.waitForTimeout(5000);
    expect(eventCount(fake, "$web_vitals")).toBe(0);
    expect(fake.text()).not.toContain("$survey_id");
    expect(fake.requests.some((r) => /survey/i.test(r.path))).toBe(false);
    expect(eventCount(fake, "$flag_call_reported")).toBe(0);
    expect(eventCount(fake, "$feature_flag_called")).toBe(0);
    // Session replay stays off: no snapshot event and no recording upload.
    expect(fake.text()).not.toContain("$snapshot");
    expect(fake.requests.some((r) => r.path.startsWith("/s/"))).toBe(false);
    // No request left the app's own server, the mock daemon or the fake host.
    const own = new Set(["http://127.0.0.1:1421", "http://127.0.0.1:7392", fake.url]);
    expect(requested.filter((u) => !own.has(new URL(u).origin))).toEqual([]);
    // Scripts, stricter: every one from the app's own server only — a script
    // from the PostHog host is an extension load, even though data requests
    // to the fake host are expected.
    expect(scripts.filter((u) => new URL(u).origin !== "http://127.0.0.1:1421")).toEqual([]);
    expect(fake.requests.some((r) => r.path.startsWith("/static/") || r.path.endsWith(".js"))).toBe(false);
  });
}
