import { expect, test } from "@playwright/test";
import { enableTelemetry, startFakePostHog, waitForEvent, waitForFlagsRequest, type FakePostHog } from "./fakePostHog";
import { refuse } from "./isolation";

// Made-up host names, resolved to 127.0.0.1 by the browser itself.
test.use({
  userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
  launchOptions: {
    ...(process.env.PW_CHROMIUM ? { executablePath: process.env.PW_CHROMIUM } : {}),
    args: [`--host-resolver-rules=MAP zzhost.test 127.0.0.1, MAP zzref.test 127.0.0.1, ${refuse(7380)}`],
  },
});

let fake: FakePostHog;
test.beforeEach(async () => { fake = await startFakePostHog(); });
test.afterEach(async () => { await fake.close(); });

for (const level of ["usage", "content"] as const) {
  test(`a made-up host name and referrer host leave no name in analytics at ${level}`, async ({ page }) => {
    await enableTelemetry(page, fake, level);
    const port = new URL(fake.url).port;
    await page.goto(`http://zzref.test:${port}/referrer?connection=ZZREFHOST42#/p/prj_ZZREFHOST42/work`);
    await page.goto(`http://zzhost.test:1421/?daemon=http://127.0.0.1:7392&connection=ZZHOST42#/p/prj_ZZHOST42/work`);
    await waitForEvent(fake, "$pageview");
    expect(fake.requests.length).toBeGreaterThan(0);
    const first = `${fake.requests[0].path}\n${fake.requests[0].raw}\n${fake.requests[0].body}`;
    expect(first).not.toContain("zzhost.test");
    expect(first).not.toContain("zzref.test");
    const flags = await waitForFlagsRequest(fake);
    expect(`${flags.path}\n${flags.raw}\n${flags.body}`).not.toContain("zzhost.test");
    expect(`${flags.path}\n${flags.raw}\n${flags.body}`).not.toContain("zzref.test");
    expect(fake.allText()).not.toContain("zzhost.test");
    expect(fake.allText()).not.toContain("zzref.test");
    expect(fake.allText()).not.toContain("ZZHOST42");
    expect(fake.text()).toContain("self-hosted");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("zzhost.test");
    await expect.poll(() => page.evaluate(() => Object.values(localStorage).join("\n"))).not.toContain("zzref.test");
  });
}
