// Parts of the app that load on demand and don't arrive: after an update, a lost connection or a
// server error, the page says so, offers what helps, and never sits at "connecting…".
import { expect, type Page, test } from "@playwright/test";

const open = (page: Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);
const XTERM = /\/src\/term\/xterm\.ts/;
// The worker's screen; app.spec.ts, on the same demo daemon, may have relaunched it before.
const DRAWN = /writing the failing test|relaunched on Event stream/;
const terminalText = (page: Page) => () =>
  page.evaluate(() => (window as any).__quark?.terminalText(decodeURIComponent(location.hash.split("/")[2] ?? "")) ?? "");

async function openWorker(page: Page) {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await expect(page).toHaveURL(/#\/t\//);
}

/** The page's own address answers as the next version of Quark would: another script. */
const update = (page: Page) => page.route((u) => u.pathname === "/", async (route) => {
  if (route.request().resourceType() !== "fetch") return route.fallback();
  await route.fulfill({ contentType: "text/html", body: '<script type="module" src="./assets/index-new.js"></script>' });
});

test("a tab left open across an update offers a reload, which keeps the draft and opens the terminal", async ({ page }) => {
  let loads = 0;
  page.on("domcontentloaded", () => { loads++; });
  await page.route(XTERM, (r) => r.fulfill({ status: 404 }));
  await update(page);
  await openWorker(page);

  const failed = page.getByTestId("terminal").getByTestId("terminal-failed");
  await expect(failed).toContainText("Quark was updated after this page was opened");
  await expect(failed.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(page.getByTestId("terminal")).not.toContainText("connecting…");

  // Nothing reloads by itself, also not after Retry, so what is being typed stays.
  const box = page.getByRole("textbox", { name: "Message the worker" });
  await box.fill("keep this half-written thought");
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect(failed).toContainText("Quark was updated");
  await expect(box).toHaveValue("keep this half-written thought");
  expect(loads).toBe(1);

  await page.unrouteAll();
  await page.getByTestId("quark-updated").getByRole("button", { name: "Reload" }).click();
  await expect.poll(terminalText(page)).toMatch(DRAWN);
  await expect(box).toHaveValue("keep this half-written thought");
  await expect(page.getByTestId("quark-updated")).toHaveCount(0);
  expect(loads).toBe(2);
});

test("a terminal whose code fails once opens by itself, without Retry", async ({ page }) => {
  let asked = 0;
  await page.route(XTERM, (r) => (asked++ === 0 ? r.fulfill({ status: 500 }) : r.fallback()));
  await openWorker(page);
  await expect.poll(terminalText(page)).toMatch(DRAWN);
  await expect(page.getByTestId("terminal-failed")).toHaveCount(0);
});

test("a terminal whose code didn't load opens with Retry, and claims no update", async ({ page }) => {
  await page.route(XTERM, (r) => r.fulfill({ status: 500 }));
  await openWorker(page);
  const failed = page.getByTestId("terminal").getByTestId("terminal-failed");
  await expect(failed).toContainText("This part of Quark didn't load.");
  await expect(page.getByTestId("quark-updated")).toHaveCount(0);
  await page.unrouteAll();
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect.poll(terminalText(page)).toMatch(DRAWN);
  await expect(failed).toHaveCount(0);
});

test("a part that doesn't load on a lost connection says that instead", async ({ page }) => {
  await page.route(XTERM, (r) => r.abort());
  await page.route((u) => u.pathname === "/", (r) => (r.request().resourceType() === "fetch" ? r.abort() : r.fallback()));
  await openWorker(page);
  await expect(page.getByTestId("terminal-failed")).toContainText("Quark can't be reached");
  await expect(page.getByTestId("quark-updated")).toHaveCount(0);
});

test("a terminal whose screen can't be read, or never comes, says so and opens with Retry", async ({ page }) => {
  await page.clock.install();
  await page.route("**/v1/terminals/*/snapshot", (r) => r.fulfill({ status: 503, json: { error: { code: "unavailable", message: "the terminal closed" } } }));
  await openWorker(page);
  const failed = page.getByTestId("terminal").getByTestId("terminal-failed");
  await expect(failed).toContainText("the terminal closed");

  await page.unrouteAll();
  let asked = 0;
  await page.route("**/v1/terminals/*/snapshot", () => { asked++; });
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect.poll(() => asked).toBe(1);
  await expect(page.getByTestId("terminal")).toContainText("connecting…");
  await page.clock.fastForward(31_000);
  await expect(failed).toContainText("Quark took too long to answer.");

  await page.unrouteAll();
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect.poll(terminalText(page)).toMatch(DRAWN);
});

test("terminal drawer: a shell whose code didn't load says so and opens with Retry", async ({ page }) => {
  await page.route(XTERM, (r) => r.fulfill({ status: 404 }));
  await update(page);
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toContainText("connected");
  await page.keyboard.press("Control+Backquote");
  const failed = page.getByTestId("shell-drawer").getByTestId("terminal-failed");
  await expect(failed).toContainText("Quark was updated after this page was opened");
  await expect(page.getByTestId("quark-updated")).toBeVisible();
  await page.unrouteAll();
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect(page.getByTestId("shell-drawer").locator('[data-testid^="shell-term-"]')).toContainText("$");
});

test("a diagram whose code didn't load is not called a mistake in the diagram", async ({ page }) => {
  await page.route(/\/deps\/mermaid\.js/, (r) => r.fulfill({ status: 404 }));
  await open(page, "#/p/quark/library");
  await page.getByText("Dispatch flow").first().click();
  const failed = page.getByTestId("artifact-mermaid-not-loaded");
  await expect(failed).toContainText("This part of Quark didn't load.");
  await page.unrouteAll();
  await failed.getByRole("button", { name: "Retry" }).click();
  await expect(page.getByTestId("artifact-diagram")).toBeVisible();
});

test("a side chat's unsent message survives a reload", async ({ page }) => {
  await open(page, "#/p/website/decisions");
  await page.getByTestId("decision-detail").getByTestId("discuss").click();
  const box = page.getByRole("textbox", { name: "Message the side chat" });
  await box.fill("not sent yet");
  await page.reload();
  await expect(box).toHaveValue("not sent yet");
});
