// The 390px picture faults: the status bar's items never overlap, the ask box
// keeps room to type, the Project tabs run the full width and fade where they
// continue, Settings sits beside the name as an icon, and a worker's buttons
// drop under its title.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";
import { SCREENS } from "./screens";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string, width = 390) =>
  page.setViewportSize({ width, height: 844 }).then(() => page.goto(`/?daemon=${DAEMON}` + hash));

test.beforeAll(async () => {
  expect((await fetch(`${DAEMON}/mock/long-text`, { method: "POST" })).ok).toBe(true);
  expect((await fetch(`${DAEMON}/mock/attribution`, { method: "POST" })).ok).toBe(true);
});

for (const [name, hash, ready] of SCREENS) {
  test(`status bar: no two visible children overlap at 390px: ${name}`, async ({ page }) => {
    await open(page, hash);
    await expect(page.locator(ready).first()).toBeAttached({ timeout: 10_000 });
    // Give the status bar time to load its quota item, which is the one that overflows.
    await page.waitForTimeout(1200);
    const found = await findOverflows(page, '[data-testid="statusbar"]');
    expect(found, JSON.stringify(found, null, 1)).toEqual([]);
    // A child squeezed to zero width still paints its text over its neighbour:
    // no child's content may be wider than the child itself.
    const squeezed = await page.evaluate(() =>
      [...(document.querySelector('[data-testid="statusbar"]') as HTMLElement).children]
        .filter((k) => k.scrollWidth > k.clientWidth + 1)
        .map((k) => `${(k as HTMLElement).dataset.testid ?? (k as HTMLElement).className}: scrollWidth ${k.scrollWidth} > clientWidth ${k.clientWidth}`));
    expect(squeezed).toEqual([]);
    const overlaps = await page.evaluate(() => {
      const bar = document.querySelector('[data-testid="statusbar"]') as HTMLElement | null;
      if (!bar) return [];
      const kids = [...bar.children]
        .map((k) => ({ el: k as HTMLElement, r: k.getBoundingClientRect() }))
        .filter(({ r }) => r.width > 1 && r.height > 1);
      const out: string[] = [];
      for (let i = 1; i < kids.length; i++) {
        const a = kids[i - 1].r, b = kids[i].r;
        const x = Math.min(a.right, b.right) - Math.max(a.left, b.left);
        const y = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        if (x > 1 && y > 1) out.push(`${kids[i - 1].el.dataset.testid ?? kids[i - 1].el.className} vs ${kids[i].el.dataset.testid ?? kids[i].el.className} by ${Math.round(x)}px`);
      }
      return out;
    });
    expect(overlaps).toEqual([]);
  });
}

for (const [name, hash] of [["inbox", "#/inbox"], ["audit log", "#/audit-log"]] as const) {
  test(`ask box: the field has at least 180px at 390px: ${name}`, async ({ page }) => {
    await open(page, hash);
    await page.waitForTimeout(600);
    const box = await page.getByLabel("Ask on the side").boundingBox();
    expect(box).not.toBeNull();
    expect(box!.width).toBeGreaterThanOrEqual(180);
  });
}

test("project tabs: full width from the left edge, faded where they continue, Settings beside the name", async ({ page }) => {
  await open(page, "#/p/longtext/work");
  await expect(page.getByTestId("nav-work")).toBeVisible();
  const info = await page.evaluate(() => {
    const tabs = document.querySelector(".ph-tabs") as HTMLElement;
    const settings = document.querySelector('[data-testid="nav-settings"]') as HTMLElement;
    const title = document.querySelector('[data-testid="project-title"]') as HTMLElement;
    const r = (el: HTMLElement) => { const b = el.getBoundingClientRect(); return { left: b.left, top: b.top, bottom: b.bottom, width: b.width }; };
    return {
      tabsLeft: r(tabs).left, tabsWidth: r(tabs).width,
      settings: r(settings), title: r(title), tabs: r(tabs),
      overflow: tabs.dataset.overflow, settingsTextVisible: (settings.querySelector(".ph-settings-text") as HTMLElement | null)?.getBoundingClientRect().width ?? -1,
    };
  });
  expect(info.tabsLeft).toBe(0);
  expect(info.tabsWidth).toBeGreaterThanOrEqual(389);
  expect(info.overflow).toBe("1");
  // Settings shares the name's row, as an icon: above the tabs, text hidden.
  expect(info.settings.top).toBeLessThan(info.tabs.top);
  expect(info.settingsTextVisible).toBe(0);
});

for (const width of [960, 1400]) {
  test(`Settings stands after the tabs, with its text, at ${width}px`, async ({ page }) => {
    await open(page, "#/p/longtext/work", width);
    await expect(page.getByTestId("nav-settings")).toBeVisible();
    const info = await page.evaluate(() => {
      const s = document.querySelector('[data-testid="nav-settings"]') as HTMLElement;
      const tabs = document.querySelector(".ph-tabs") as HTMLElement;
      const name = document.querySelector(".ph-name") as HTMLElement;
      const last = tabs.querySelector('a:last-of-type') as HTMLElement;
      const r = (el: HTMLElement) => { const b = el.getBoundingClientRect(); return { left: b.left, right: b.right, top: b.top, bottom: b.bottom }; };
      return { settings: r(s), tabs: r(tabs), last: r(last), parent: s.parentElement?.className,
        textWidth: (s.querySelector(".ph-settings-text") as HTMLElement).getBoundingClientRect().width };
    });
    expect(info.textWidth).toBeGreaterThan(0);
    await expect(page.getByTestId("nav-settings")).toHaveCount(1);
    // After the tabs, not beside the name: a direct child of the header, to the
    // right of the last tab or on a row under the tabs.
    expect(info.parent).toBe("project-header");
    const afterTabs = info.settings.left >= info.last.right - 1;
    const underTabs = info.settings.top >= info.tabs.bottom - 1;
    expect(afterTabs || underTabs, JSON.stringify(info)).toBe(true);
  });
}

test("project tabs: scrolling to the end takes the fade away and shows the last tab", async ({ page }) => {
  await open(page, "#/p/longtext/work");
  await expect(page.getByTestId("nav-metrics")).toBeVisible();
  const nav = page.locator(".ph-tabs");
  await expect(nav).toHaveAttribute("data-overflow", "1");
  await nav.evaluate((el) => { el.scrollLeft = el.scrollWidth; });
  await expect(nav).toHaveAttribute("data-overflow", "");
  const info = await page.evaluate(() => {
    const nav = document.querySelector(".ph-tabs") as HTMLElement;
    const last = nav.querySelector('a:last-of-type') as HTMLElement;
    const b = last.getBoundingClientRect(), n = nav.getBoundingClientRect();
    return { lastRight: b.right, navRight: n.right };
  });
  expect(info.lastRight).toBeLessThanOrEqual(info.navRight + 1);
});

test("project tabs: with no terminal toggle the strip stays inside the page at 390px", async ({ page }) => {
  await page.route("**/v1/health", async (route) => {
    const res = await route.fetch();
    const body = await res.json();
    await route.fulfill({ response: res, json: { ...body, capabilities: { ...body.capabilities, shells: false } } });
  });
  await open(page, "#/p/longtext/work");
  await expect(page.getByTestId("nav-work")).toBeVisible();
  const info = await page.evaluate(() => {
    const tabs = document.querySelector(".ph-tabs") as HTMLElement;
    const b = tabs.getBoundingClientRect();
    return { left: b.left, right: b.right, win: window.innerWidth, doc: document.documentElement.scrollWidth };
  });
  expect(info.left).toBeGreaterThanOrEqual(0);
  expect(info.right).toBeLessThanOrEqual(info.win + 1);
  expect(info.doc).toBeLessThanOrEqual(info.win + 1);
});

test("opening Metrics directly at 390px brings its tab into the strip, and an event does not move it again", async ({ page }) => {
  await open(page, "#/p/longtext/metrics");
  await expect(page.getByTestId("nav-metrics")).toBeVisible();
  await expect.poll(() => page.evaluate(() => {
    const nav = document.querySelector(".ph-tabs") as HTMLElement;
    const tab = document.querySelector('[data-testid="nav-metrics"]') as HTMLElement;
    const b = tab.getBoundingClientRect(), n = nav.getBoundingClientRect();
    return b.left >= n.left - 1 && b.right <= n.right + 1;
  })).toBe(true);
  // Move the row by hand, then change the Project through the daemon: the
  // current-tab effect must not scroll the row back.
  await page.locator(".ph-tabs").evaluate((el) => { el.scrollLeft = 0; });
  const before = await page.evaluate(() => (document.querySelector(".ph-tabs") as HTMLElement).scrollLeft);
  const r1 = await page.request.post(`${DAEMON}/v1/projects/longtext:archive`);
  expect(r1.ok()).toBe(true);
  const r2 = await page.request.post(`${DAEMON}/v1/projects/longtext:unarchive`);
  expect(r2.ok()).toBe(true);
  await page.waitForTimeout(500);
  expect(await page.evaluate(() => (document.querySelector(".ph-tabs") as HTMLElement).scrollLeft)).toBe(before);
});

test("worker view: the buttons go under the title at 390px", async ({ page }) => {
  const tasks = await (await page.request.get(`${DAEMON}/v1/projects/longtext/tasks`)).json() as { id: string; state: string }[];
  const running = tasks.find((t) => t.state === "running")!;
  await open(page, `#/t/${running.id}`);
  await page.waitForTimeout(800);
  const info = await page.evaluate(() => {
    const head = document.querySelector(".worker-head") as HTMLElement;
    const h1 = head.querySelector("h1") as HTMLElement;
    const expand = head.querySelector('[data-testid="worker-expand"]') as HTMLElement;
    return { h1Bottom: h1.getBoundingClientRect().bottom, expandTop: expand.getBoundingClientRect().top };
  });
  expect(info.expandTop).toBeGreaterThanOrEqual(info.h1Bottom);
});
