// The terminal drawer: the current Project's shells, toggled with Ctrl+` (not Cmd+`), streamed on their own socket.
import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("terminal drawer: Ctrl+` opens the Project's shell, keys reach it, and Cmd+` leaves it alone", async ({ page }) => {
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toContainText("connected");
  const drawer = page.getByTestId("shell-drawer");

  await page.keyboard.press("Meta+Backquote");
  await expect(drawer).toHaveCount(0);
  await page.keyboard.press("Control+Backquote");
  await expect(drawer).toBeVisible();

  // The drawer opens a shell in this Project, and typing goes to it.
  const term = drawer.locator('[data-testid^="shell-term-"]');
  await expect(term).toBeVisible();
  await expect(drawer.getByText("opening…")).toHaveCount(0);
  // Keys reach the shell once its stream is live, which its prompt shows.
  await expect(term).toContainText("$");
  await term.click();
  await page.keyboard.type("echo drawer-ok");
  await expect(term).toContainText("echo drawer-ok");

  // The shell belongs to this Project, not to the others.
  const mine = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/website/shells")).json());
  expect(mine.length).toBeGreaterThanOrEqual(1);
  expect(mine.every((s: any) => s.project_id === "website")).toBe(true);

  // Away from a Project, the open drawer says to open one.
  await open(page, "#/accounts");
  await expect(drawer).toBeVisible();
  await expect(page.getByTestId("shell-no-project")).toBeVisible();
  await expect(page.getByTestId("shell-new")).toBeDisabled();
});

test("terminal drawer: a shell whose stream is cut comes back, with the keys typed meanwhile", async ({ page }) => {
  let streams = 0;
  let cut = () => {};
  await page.routeWebSocket(/\/v1\/shells\/.*\/stream/, (ws) => {
    streams++;
    ws.connectToServer();
    cut = () => void ws.close();
  });
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toContainText("connected");
  await page.keyboard.press("Control+Backquote");
  const term = page.getByTestId("shell-drawer").locator('[data-testid^="shell-term-"]').first();
  await expect(term).toContainText("$");
  await term.click();
  const before = streams;
  cut();
  await page.keyboard.type("echo still-here");
  await expect(term).toContainText("echo still-here");
  expect(streams).toBeGreaterThan(before);
});
