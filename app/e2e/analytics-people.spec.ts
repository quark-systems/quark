import { expect, test, type Page } from "@playwright/test";
import { enableTelemetry, eventCount, startFakePostHog, waitForEvent, type FakePostHog } from "./fakePostHog";

// At `content`, a click sends the clicked element's text. A connection row is
// a link whose text is the signed-in device's name, so clicking it must send
// the click with no trace of the name, in either element form. An ordinary
// control click still sends its text. Run with and without the chain-only
// server config.
const DAEMON = "http://127.0.0.1:7392";
const DEVICE = "Zoe's Laptop";

test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

let fake: FakePostHog;
test.afterEach(async () => { await fake.close(); });

/** Seed the desktop shell's connection list with one signed-in device. */
async function seedDevice(page: Page) {
  await page.addInitScript(() => {
    const w = window as any;
    if (!sessionStorage.getItem("seeded-people")) {
      sessionStorage.setItem("seeded-people", "1");
      localStorage.setItem("quark.connections", JSON.stringify([
        { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" },
        { id: "daemon:http://127.0.0.1:7393", kind: "local", name: "Zoe's Laptop", custom_name: "Zoe's Laptop", address: "http://127.0.0.1:7393", last_used: "" },
      ]));
    }
    w.__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args: any) => (cmd === "connections_list" ? JSON.parse(localStorage.getItem("quark.connections") ?? "[]") : null),
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" }, windowLabel: "main" },
    };
  });
}

for (const chainOnly of [false, true]) {
  test(`a signed-in device's name stays out of clicks at content${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
    fake = await startFakePostHog({ elementsChainAsString: chainOnly });
    await enableTelemetry(page, fake, "content");
    await seedDevice(page);
    await page.goto(`/?daemon=${DAEMON}#/connections`);
    await waitForEvent(fake, "$pageview");
    const row = page.getByTestId("connections-row-daemon:http://127.0.0.1:7393");
    await expect(row).toContainText(DEVICE);
    const before = eventCount(fake, "$autocapture");
    await row.locator("a").click();
    // Beside the name, in the same link: the link's text still holds it.
    await row.locator("a > span").last().click();
    await page.evaluate(() => {
      const b = document.createElement("button");
      b.type = "button"; b.textContent = "control-people";
      document.body.append(b);
    });
    await page.getByRole("button", { name: "control-people", exact: true }).click();
    await waitForEvent(fake, "$autocapture", before + 3);
    const text = fake.allText();
    expect(text).not.toContain(DEVICE);
    expect(text).toContain("control-people");
  });

  test(`a connection's name stays out of the closed launch dropdown click at content${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
    fake = await startFakePostHog({ elementsChainAsString: chainOnly });
    await enableTelemetry(page, fake, "content");
    await seedDevice(page);
    await page.goto(`/?daemon=${DAEMON}#/connections`);
    await waitForEvent(fake, "$pageview");
    const trigger = page.getByTestId("connections-launch").getByRole("combobox");
    await trigger.click();
    await page.getByRole("option", { name: DEVICE }).locator("span").first().click();
    await expect(trigger).toContainText(DEVICE);
    const before = eventCount(fake, "$autocapture");
    await trigger.click({ position: { x: 20, y: 10 } });
    await page.keyboard.press("Escape");
    await waitForEvent(fake, "$autocapture", before + 1);
    expect(fake.allText()).not.toContain(DEVICE);
  });

  test(`a device's name stays out of a click on the sign-out dialog heading at content${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
    fake = await startFakePostHog({ elementsChainAsString: chainOnly });
    await enableTelemetry(page, fake, "content");
    await seedDevice(page);
    await page.route(`${DAEMON}/v1/health`, async (r) => {
      const res = await r.fetch();
      return r.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
    });
    await page.route(`${DAEMON}/v1/paired-devices**`, (r) => r.fulfill({ json: [{ id: "dev_2", name: DEVICE, kind: "phone", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current: false }], headers: { "access-control-allow-origin": "*" } }));
    await page.goto(`/?daemon=${DAEMON}#/connections/${encodeURIComponent(`daemon:${DAEMON}`)}`);
    await waitForEvent(fake, "$pageview");
    await page.getByTestId("signed-in-devices").getByRole("button", { name: `Sign out ${DEVICE}` }).click();
    const dialog = page.getByTestId("end-device");
    await expect(dialog).toContainText(`Sign out ${DEVICE}?`);
    const before = eventCount(fake, "$autocapture");
    await dialog.getByRole("heading").click();
    await waitForEvent(fake, "$autocapture", before + 1);
    expect(fake.allText()).not.toContain(DEVICE);
  });

  test(`a signed-in device's name stays out of switcher menu clicks at content${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
    fake = await startFakePostHog({ elementsChainAsString: chainOnly });
    await enableTelemetry(page, fake, "content");
    await seedDevice(page);
    await page.goto(`/?daemon=${DAEMON}#/`);
    await waitForEvent(fake, "$pageview");
    const before = eventCount(fake, "$autocapture");
    await page.getByTestId("connection-switcher").click();
    await page.getByTestId("ui-menu").getByTestId("connection-daemon:http://127.0.0.1:7393").click();
    await waitForEvent(fake, "$autocapture", before + 2);
    expect(fake.allText()).not.toContain(DEVICE);
  });
}
