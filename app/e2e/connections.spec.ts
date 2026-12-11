// The connection switcher: every connection the app has used, in one status bar menu.
import { expect, test } from "@playwright/test";

test("connection switcher: lists this daemon and Quark Cloud's Clusters, and takes another address", async ({ page }) => {
  // A Cluster this app reached before, and the daemon it shows now.
  await page.addInitScript(() => {
    if (localStorage.getItem("quark.connections")) return;
    localStorage.setItem("quark.connections", JSON.stringify([
      { id: "cloud:https://cloud.quark.example|dp_pilot", kind: "cloud", name: "pilot", address: "https://pilot.example",
        control: "https://cloud.quark.example", cluster: "dp_pilot", last_used: "2026-12-01T00:00:00Z", state: { asleep: true } },
    ]));
  });
  await page.goto("/?daemon=http://127.0.0.1:7392#/");
  await expect(page.getByTestId("connection")).toContainText("connected");

  const switcher = page.getByTestId("connection-switcher");
  await expect(switcher).toContainText("127.0.0.1:7392");
  await switcher.click();
  const menu = page.getByTestId("ui-menu");
  await expect(menu.getByText("This computer and other daemons")).toBeVisible();
  await expect(menu.getByTestId("connection-daemon:http://127.0.0.1:7392")).toContainText("this window");
  await expect(menu.getByText("Quark Cloud · cloud.quark.example")).toBeVisible();
  await expect(menu.getByTestId("connection-cloud:https://cloud.quark.example|dp_pilot")).toContainText("asleep");
  // A plain browser has no windows or Quark Cloud sign-in of its own.
  await expect(menu.getByTestId("connection-new-window")).toHaveCount(0);
  await expect(menu.getByTestId("connection-open-cloud")).toHaveCount(0);

  await menu.getByTestId("connection-add-address").click();
  await expect(page.getByRole("textbox", { name: "Daemon URL" })).toHaveValue("http://127.0.0.1:7392");
  await page.keyboard.press("Escape");
  await expect(switcher).toBeVisible();
});
