// Below the left-list breakpoint the page gets the full width: no screen scrolls
// sideways as a whole page at 390px or 768px (wide content scrolls inside its own
// box), and the header, dock and status bar never overlap each other.
import { expect, test, type Page } from "@playwright/test";
import { findOverflows } from "./overflow";
import { PEOPLE_SCREENS, SCREENS } from "./screens";

const DAEMON = "http://127.0.0.1:7392";
const open = (page: Page, hash: string) => page.goto(`/?daemon=${DAEMON}` + hash);

test.beforeAll(async () => {
  const r = await fetch(`${DAEMON}/mock/long-text`, { method: "POST" });
  expect(r.ok).toBe(true);
  const a = await fetch(`${DAEMON}/mock/attribution`, { method: "POST" });
  expect(a.ok).toBe(true);
});

async function expectNoPageScroll(page: Page) {
  const widths = await page.evaluate(() => ({
    doc: document.documentElement.scrollWidth,
    body: document.body.scrollWidth,
    win: window.innerWidth,
  }));
  expect(widths.doc, `document ${widths.doc}px in a ${widths.win}px window`).toBeLessThanOrEqual(widths.win + 1);
  expect(widths.body, `body ${widths.body}px in a ${widths.win}px window`).toBeLessThanOrEqual(widths.win + 1);
}

async function expectChromeApart(page: Page) {
  const boxes = await page.evaluate(() => {
    const rect = (sel: string) => {
      const el = document.querySelector(sel) as HTMLElement | null;
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return r.height > 1 ? { top: r.top, bottom: r.bottom, left: r.left, right: r.right } : null;
    };
    return {
      header: rect(".header, .project-header, .library-all-head, .coord-head"),
      dock: rect('[data-testid="dock"]'),
      status: rect('[data-testid="statusbar"]'),
    };
  });
  const overlap = (a: NonNullable<typeof boxes.header>, b: NonNullable<typeof boxes.header>) =>
    Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1 &&
    Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1;
  if (boxes.header && boxes.dock) expect(overlap(boxes.header, boxes.dock), JSON.stringify(boxes)).toBe(false);
  if (boxes.header && boxes.status) expect(overlap(boxes.header, boxes.status), JSON.stringify(boxes)).toBe(false);
  if (boxes.dock && boxes.status) expect(overlap(boxes.dock, boxes.status), JSON.stringify(boxes)).toBe(false);
  // Inside the chrome itself, no child's text runs out of its box or over a neighbour.
  for (const root of [".header, .project-header, .library-all-head, .coord-head", '[data-testid="dock"]', '[data-testid="statusbar"]']) {
    if (await page.locator(root).first().count()) {
      const found = await findOverflows(page, root);
      expect(found, `${root}: ${JSON.stringify(found, null, 1)}`).toEqual([]);
    }
  }
}

async function checkScreen(page: Page, name: string, hash: string, ready: string) {
  await open(page, hash);
  // Each screen's own mark: a screen that never loads must fail, not pass.
  await expect(page.locator(ready).first()).toBeAttached({ timeout: 10_000 });
  await page.waitForTimeout(300);
  await expectNoPageScroll(page);
  await expectChromeApart(page);
}

for (const width of [390, 768]) for (const [name, hash, ready] of SCREENS) {
  test(`narrow: no page-wide sideways scroll and chrome apart at ${width}px: ${name}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await checkScreen(page, name, hash, ready);
  });
}

for (const [name, hash, ready] of PEOPLE_SCREENS) {
  test(`narrow: no page-wide sideways scroll and chrome apart at 390px: ${name}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await checkScreen(page, name, hash, ready);
  });
}
