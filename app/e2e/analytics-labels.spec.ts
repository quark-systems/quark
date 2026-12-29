import { expect, test } from "@playwright/test";
import { enableTelemetry, eventCount, startFakePostHog, waitForEvent, type FakePostHog } from "./fakePostHog";

// Element labels built from ids: the clicked element and the elements around it.
// Nothing of the id, the address or the ordinary-word id may reach the fake host,
// while an ordinary click must arrive with its type and role. Run with and
// without the server config that makes posthog-js send only the element chain.
const ID = "ZZLABELID42";
const ADDRESS = "https://quark.example.test/pair/ZZLABELADDR42";
const ORDINARY = "old-prototype";

test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

let fake: FakePostHog;
test.afterEach(async () => { await fake.close(); });

for (const level of ["usage", "content"] as const) {
  for (const chainOnly of [false, true]) {
    test(`click labels hold no ids or addresses at ${level}${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
      fake = await startFakePostHog({ elementsChainAsString: chainOnly });
      await enableTelemetry(page, fake, level);
      await page.goto("/?daemon=http://127.0.0.1:7392#/p/quark");
      await waitForEvent(fake, "$pageview");
      const before = eventCount(fake, "$autocapture");
      await page.evaluate(({ id, address, ordinary }) => {
        const wrap = document.createElement("div");
        wrap.setAttribute("data-testid", `updates-row-${id}`);
        wrap.id = `zz-ancestor-${id}`;
        const row = document.createElement("button");
        row.type = "button";
        row.setAttribute("data-testid", `updates-row-${id}`);
        row.id = `zz-row-${id}`;
        row.textContent = "row";
        wrap.append(row);
        const addr = document.createElement("button");
        addr.type = "button";
        addr.setAttribute("data-testid", `connections-row-${address}`);
        addr.textContent = "address";
        const plain = document.createElement("button");
        plain.type = "button";
        plain.setAttribute("data-testid", `device-${ordinary}`);
        plain.textContent = "ordinary";
        const messy = document.createElement("button");
        messy.type = "button";
        messy.setAttribute("role", "old-prototype");
        messy.className = `zz-class-${id}`;
        messy.name = `zz-name-${id}`;
        messy.title = `zz-title-${id}`;
        messy.setAttribute("aria-label", `zz-aria-${id}`);
        messy.setAttribute("data-unlisted", `zz-data-${id}`);
        messy.id = `zz-element-${id}`;
        messy.textContent = "messy";
        const control = document.createElement("button");
        control.type = "button";
        control.setAttribute("role", "button");
        control.setAttribute("data-testid", "device-add");
        control.textContent = "control";
        document.body.append(wrap, addr, plain, messy, control);
      }, { id: ID, address: ADDRESS, ordinary: ORDINARY });
      await page.getByRole("button", { name: "row", exact: true }).click();
      await page.getByRole("button", { name: "address", exact: true }).click();
      await page.getByRole("button", { name: "ordinary", exact: true }).click();
      await page.locator("button").filter({ hasText: /^messy$/ }).click();
      // The control click is last: waiting for it to arrive proves the clicks
      // before it have been sent too, without waiting for a time.
      await page.getByRole("button", { name: "control", exact: true }).click();
      await waitForEvent(fake, "$autocapture", before + 5);
      const text = fake.allText();
      expect(fake.refused).toEqual([]);
      expect(text).not.toContain(ID);
      expect(text).not.toContain("ZZLABELADDR42");
      expect(text).not.toContain(ORDINARY);
      expect(text).not.toContain("quark.example.test");
      expect(text).not.toContain("attr__id");
      expect(text).not.toContain("attr_id");
      expect(text).not.toContain("data-testid");
      // The control click arrived, with its type and role, in whichever form
      // this config sent the elements.
      if (chainOnly) {
        expect(text).toContain('attr__type=\\"button\\"');
        expect(text).toContain('attr__role=\\"button\\"');
      } else {
        expect(text).toContain('"attr__type":"button"');
        expect(text).toContain('"attr__role":"button"');
      }
    });
  }
}
