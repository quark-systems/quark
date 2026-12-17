import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("About shows exactly which app and quarkd are running, from the app menu and the status bar", async ({ page }) => {
  await open(page, "#/");
  await page.getByTestId("app-menu").click();
  await page.getByTestId("nav-about").click();
  const about = page.getByTestId("about");
  // The mock quarkd is a build 51 changes after its release: it says so and links the changes and the commit.
  await expect(page.getByTestId("about-daemon-version")).toHaveText("0.5.0-beta.2+51.gdefcd16d17d2");
  await expect(page.getByTestId("about-daemon")).toContainText("51 changes after 0.5.0-beta.2");
  await expect(page.getByTestId("about-daemon").getByRole("link", { name: "What changed" }))
    .toHaveAttribute("href", "https://github.com/quark-systems/quark/compare/v0.5.0-beta.2...defcd16d17d2");
  await expect(page.getByTestId("about-app-version")).not.toBeEmpty();
  await expect(about).not.toContainText("Quark Cloud");
  // The status bar's version is the full one and opens About.
  await open(page, "#/");
  await expect(page.getByTestId("statusbar-version")).toContainText("0.5.0-beta.2+51.gdefcd16d17d2");
  await page.getByTestId("statusbar-version").click();
  await expect(page.getByTestId("about")).toBeVisible();
});
