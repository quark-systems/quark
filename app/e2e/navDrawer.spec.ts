// The left list as a drawer below 960px: hidden at start, opened by the header button,
// closed by the scrim, Escape or choosing a place, focus in and back, menus inside it,
// and growing past the breakpoint shows the normal list again.
import { expect, test, type Page } from "@playwright/test";

const open = (page: Page, hash: string, width = 390) => {
  return page.setViewportSize({ width, height: 844 }).then(() => page.goto("/?daemon=http://127.0.0.1:7392" + hash));
};

async function expectClosed(page: Page) {
  await expect(page.getByTestId("left-list-drawer")).toHaveCount(0);
  await expect(page.getByTestId("left-list-scrim")).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(0);
  await expect(page.getByTestId("left-list-opener")).toHaveAttribute("aria-expanded", "false");
}

async function expectOpen(page: Page) {
  const drawer = page.getByTestId("left-list-drawer");
  await expect(drawer).toBeVisible();
  await expect(page.getByTestId("left-list-scrim")).toBeVisible();
  await expect(page.getByTestId("left-list-opener")).toHaveAttribute("aria-expanded", "true");
  await expect.poll(async () => (await drawer.boundingBox())?.x).toBe(0);
  const box = await drawer.boundingBox();
  expect(box).not.toBeNull();
  expect(box!.width).toBeLessThanOrEqual(321);
  // The page behind is not reachable: focus starts inside the list.
  await expect.poll(() => page.evaluate(() => {
    const d = document.querySelector('[data-testid="left-list-drawer"]');
    return d?.contains(document.activeElement) ?? false;
  })).toBe(true);
}

test("drawer at 390px: closed at start, opener opens it, Escape returns focus", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await expectClosed(page);
  await expect(page.getByTestId("left-list-opener")).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.keyboard.press("Escape");
  await expectClosed(page);
  await expect(page.getByTestId("left-list-opener")).toBeFocused();
});

test("drawer at 390px: the scrim closes it", async ({ page }) => {
  await open(page, "#/p/quark");
  await expect(page.getByTestId("coordinator-chat")).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByTestId("left-list-scrim").click({ position: { x: 380, y: 400 } });
  await expectClosed(page);
});

test("drawer at 390px: choosing a place closes it, including the place already open", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByTestId("nav-libraries").click();
  await expect(page).toHaveURL(/#\/library$/);
  await expectClosed(page);

  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByTestId("nav-libraries").click();
  await expectClosed(page);
});

test("drawer at 390px: a menu inside stays on top; Escape closes the menu first", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByRole("button", { name: "App menu" }).click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("ui-menu")).toHaveCount(0);
  await expect(page.getByTestId("left-list-drawer")).toBeVisible();
  await page.keyboard.press("Escape");
  await expectClosed(page);
});

test("drawer at 390px: an Escape in the instant a menu in it closes still closes the drawer", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByRole("button", { name: "App menu" }).click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  // Press Escape to the focused element the moment the menu leaves the page:
  // before Radix re-arms the drawer's own Escape listener, so only a handler
  // on the drawer's content can take it. Without that handler the drawer
  // stays open and expectClosed times out.
  await page.evaluate(() => {
    const observer = new MutationObserver(() => {
      if (!document.querySelector('[data-testid="ui-menu"]')) {
        observer.disconnect();
        document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
  });
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("ui-menu")).toHaveCount(0);
  await expectClosed(page);
});

test("drawer at 390px: an Escape in the instant a menu in it closes still closes the drawer, focus on the body", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByRole("button", { name: "App menu" }).click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  // Same instant as the test above, but the press lands on the body, outside
  // the drawer: focus may not have been restored into the drawer yet.
  await page.evaluate(() => {
    const observer = new MutationObserver(() => {
      if (!document.querySelector('[data-testid="ui-menu"]')) {
        observer.disconnect();
        document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      }
    });
    observer.observe(document.body, { childList: true, subtree: true });
  });
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("ui-menu")).toHaveCount(0);
  await expectClosed(page);
});

test("drawer at 390px: Escape over a dialog a collection menu opened closes only the dialog", async ({ page }) => {
  await page.route("**/v1/collections", async (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: [{ id: "col-1", name: "Office", position: 0, collapsed: false, projects: ["quark"], created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z" }] });
    return route.continue();
  });
  await open(page, "#/", 390);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByTestId("ll-collection-menu").first().click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  await page.getByRole("menuitem", { name: "Remove collection" }).click();
  await expect(page.getByTestId("remove-collection")).toBeVisible();
  await expect(page.getByTestId("remove-collection-name")).toBeFocused();
  // The dialog's layer only takes Escape once it is registered as the
  // highest layer, which also flips its pointer-events to auto: wait for
  // that, or the press lands before the layer is armed.
  await expect.poll(() => page.evaluate(() => {
    const el = document.querySelector('[data-testid="remove-collection"]');
    return el ? getComputedStyle(el).pointerEvents : "";
  })).toBe("auto");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("remove-collection")).toHaveCount(0);
  await expect(page.getByTestId("left-list-drawer")).toBeVisible();
  await expect(page.getByTestId("left-list-scrim")).toBeVisible();
  await expect(page.getByTestId("left-list-opener")).toHaveAttribute("aria-expanded", "true");
});

test("drawer at 768px: opens and closes like at 390px", async ({ page }) => {
  await open(page, "#/inbox", 768);
  await expect(page.getByTestId("inbox-card").first()).toBeVisible();
  await expectClosed(page);
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.keyboard.press("Escape");
  await expectClosed(page);
});

test("growing past 960px while open shows the normal list, once, with its scroll kept", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 400 });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  // Scroll the list, then grow: the drawer closes and the same list stays, scrolled.
  await page.evaluate(() => {
    const el = document.querySelector(".ll-projects") as HTMLElement;
    el.scrollTop = 60;
  });
  await expect.poll(() => page.evaluate(() => (document.querySelector(".ll-projects") as HTMLElement).scrollTop)).toBeGreaterThan(0);
  await page.waitForTimeout(250); // let the scroll event land before growing
  await page.setViewportSize({ width: 1400, height: 400 });
  await expect(page.getByTestId("left-list-drawer")).toHaveCount(0);
  await expect(page.getByTestId("left-list-opener")).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(1);
  await expect.poll(() => page.evaluate(() => (document.querySelector(".ll-projects") as HTMLElement).scrollTop)).toBeGreaterThan(0);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
});

test("at 959px the drawer is the list; at 960px the normal list is", async ({ page }) => {
  await open(page, "#/", 959);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await expect(page.getByTestId("left-list-opener")).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(0);
  await page.setViewportSize({ width: 960, height: 900 });
  await expect(page.getByTestId("left-list-opener")).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(1);
});

const scrollList = (page: Page, top: number) => page.evaluate((t) => {
  const el = document.querySelector(".ll-projects") as HTMLElement;
  el.scrollTop = t === -1 ? el.scrollHeight : t;
}, top);
const listScroll = (page: Page) => page.evaluate(() => (document.querySelector(".ll-projects") as HTMLElement).scrollTop);

test("scroll: down and back to the top at 1400px stays at the top when an event arrives", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 400 });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await scrollList(page, -1);
  await expect.poll(() => listScroll(page)).toBeGreaterThan(0);
  await page.waitForTimeout(250); // let the scroll event land before scrolling back
  await scrollList(page, 0);
  await expect.poll(() => listScroll(page)).toBe(0);
  // Archiving a project emits project.updated and re-renders the list; the saved 0 must hold.
  const probe = await (await page.request.post("http://127.0.0.1:7392/v1/projects", { data: { name: "Scroll probe project" } })).json() as { id: string };
  const r = await page.request.post(`http://127.0.0.1:7392/v1/projects/${probe.id}:archive`);
  expect(r.ok()).toBe(true);
  await page.waitForTimeout(500);
  expect(await listScroll(page)).toBe(0);
});

test("scroll: down and back to the top in the drawer stays at the top when an event arrives", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 400 });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await scrollList(page, -1);
  await expect.poll(() => listScroll(page)).toBeGreaterThan(0);
  await page.waitForTimeout(250); // let the scroll event land before scrolling back
  await scrollList(page, 0);
  await expect.poll(() => listScroll(page)).toBe(0);
  const probe = await (await page.request.post("http://127.0.0.1:7392/v1/projects", { data: { name: "Scroll probe project" } })).json() as { id: string };
  const r = await page.request.post(`http://127.0.0.1:7392/v1/projects/${probe.id}:archive`);
  expect(r.ok()).toBe(true);
  await page.waitForTimeout(500);
  expect(await listScroll(page)).toBe(0);
  await expectOpen(page);
});

test("scroll: a place in the middle is kept when the drawer closes and opens again", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 400 });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await scrollList(page, -1);
  await expect.poll(() => listScroll(page)).toBeGreaterThan(0);
  await page.keyboard.press("Escape");
  await expectClosed(page);
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await expect.poll(() => listScroll(page)).toBeGreaterThan(0);
});

test("drawer: Escape in a rename field ends only the rename", async ({ page }) => {
  await page.route("**/v1/collections", async (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: [{ id: "col-1", name: "Office", position: 0, collapsed: false, projects: ["quark"], created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z" }] });
    return route.continue();
  });
  await open(page, "#/", 390);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await page.getByTestId("ll-collection-menu").first().click();
  await page.getByRole("menuitem", { name: "Rename" }).click();
  const field = page.getByTestId("ll-collection-rename");
  await expect(field).toBeVisible();
  await field.fill("Renamed");
  await page.keyboard.press("Escape");
  await expect(field).toHaveCount(0);
  await expect(page.getByTestId("left-list-drawer")).toBeVisible();
});

test("at 390px: closing a worker tab brings the coordinator chat back by touch", async ({ page }) => {
  await open(page, "#/p/quark", 390);
  await page.waitForTimeout(800);
  // Open a worker through its tab row is not needed: use the worker view directly.
  const tasks = await (await page.request.get("http://127.0.0.1:7392/v1/projects/quark/tasks")).json() as { id: string; state: string }[];
  const running = tasks.find((t) => t.state === "running") ?? tasks[0];
  await page.goto(`/?daemon=http://127.0.0.1:7392#/t/${running.id}`);
  await page.waitForTimeout(800);
  const close = page.getByTestId("panel-worker-close").first();
  await expect(close).toBeVisible();
  await close.click();
  await expect(page.getByTestId("coordinator-chat")).toBeVisible();
});

test("the Ungrouped fold survives the drawer closing and crossing 960px", async ({ page }) => {
  await page.route("**/v1/collections", async (route) => {
    if (route.request().method() === "GET") return route.fulfill({ json: [{ id: "col-1", name: "Office", position: 0, collapsed: false, projects: ["quark"], created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z" }] });
    return route.continue();
  });
  const ungroupedToggle = page.getByTestId("ll-collection-toggle").filter({ hasText: "Ungrouped" });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await expect(ungroupedToggle).toHaveAttribute("aria-expanded", "true");
  await ungroupedToggle.click();
  await expect(ungroupedToggle).toHaveAttribute("aria-expanded", "false");
  // Close and open the drawer: still folded.
  await page.keyboard.press("Escape");
  await expectClosed(page);
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await expect(ungroupedToggle).toHaveAttribute("aria-expanded", "false");
  // Grow past the breakpoint: wait until the drawer and opener are gone and
  // the wide list is there before looking at the fold. The fold alone also
  // passes while the drawer is still open over the page.
  await page.setViewportSize({ width: 1400, height: 900 });
  await expect(page.getByTestId("left-list-drawer")).toHaveCount(0);
  await expect(page.getByTestId("left-list-opener")).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(1);
  await expect(ungroupedToggle).toHaveAttribute("aria-expanded", "false");
  // Shrink back: wait until the drawer is closed before pressing the opener,
  // or a still-open drawer intercepts the click.
  await page.setViewportSize({ width: 390, height: 844 });
  await expectClosed(page);
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await expect(ungroupedToggle).toHaveAttribute("aria-expanded", "false");
});

test("the list exists once, at 390px and at 1400px", async ({ page }) => {
  await open(page, "#/", 390);
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  expect(await page.locator('nav[aria-label="Projects"]').count()).toBe(0);
  await page.getByTestId("left-list-opener").click();
  await expectOpen(page);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(1);
  await page.setViewportSize({ width: 1400, height: 900 });
  await expect(page.getByTestId("left-list-drawer")).toHaveCount(0);
  await expect(page.getByTestId("left-list-opener")).toHaveCount(0);
  await expect(page.getByRole("navigation", { name: "Projects" })).toHaveCount(1);
  await expect(page.getByTestId("ll-inbox")).toHaveCount(1);
});
