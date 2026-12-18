import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("system health: a light in the status bar, a banner while work is stopped, and what to do", async ({ page }) => {
  let health: object = { level: "ok", headline: "Everything is working.", checks: [], checked_at: new Date().toISOString() };
  await page.route("**/v1/system-health*", (r) => r.fulfill({ json: health }));

  await open(page, "#/");
  await expect(page.getByTestId("statusbar-health")).toHaveText("Healthy");
  await expect(page.getByTestId("health-banner")).toHaveCount(0);

  health = {
    level: "down",
    headline: "New workers can't start: Quark is repairing the worker hosts. (1 other problem)",
    checked_at: new Date().toISOString(),
    checks: [
      {
        id: "worker_hosts.repairing", area: "worker_hosts", state: "repairing", blocks_work: true,
        title: "New workers can't start: Quark is repairing the worker hosts.",
        summary: "Workers there pause and carry on from where they were when it is back. Nothing to do.",
        detail: "worker-host-1: repairing it: restarting from its last saved state",
        since: new Date(Date.now() - 12 * 60_000).toISOString(),
      },
      {
        id: "account.acc_1.signed_out", area: "accounts", state: "needs_you", blocks_work: false,
        title: "Work Claude is signed out.", summary: "Workers that use this account can't start until it is signed in again.",
        action: { label: "Open Accounts", target: "accounts" },
      },
    ],
  };
  await page.getByTestId("statusbar-health").click();
  await page.getByTestId("health-check-again").click();

  await expect(page.getByTestId("statusbar-health")).toHaveText("Workers can't start");
  await expect(page.getByTestId("statusbar-health")).toHaveAttribute("data-level", "down");
  const banner = page.getByTestId("health-banner");
  await expect(banner).toContainText("New workers can't start");
  await expect(banner).toHaveAttribute("data-tone", "danger");
  const panel = page.getByTestId("health-panel");
  await expect(panel.getByTestId("health-check")).toHaveCount(2);
  await expect(panel).toContainText("for 12m");
  await expect(panel).toContainText("worker-host-1");
  await panel.getByTestId("health-action").click();
  await expect(page).toHaveURL(/#\/accounts/);

  await page.getByTestId("health-banner-details").click();
  await expect(page.getByTestId("health-panel")).toBeVisible();
});
