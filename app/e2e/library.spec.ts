import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("library: browse artifacts, open one beside the coordinator, pick an old version and expand", async ({ page }) => {
  await open(page, "#/p/quark/library");
  const lib = page.getByTestId("library");
  // Pinned first, then the rest; filters by kind.
  await expect(lib.getByRole("heading", { name: "Pinned" })).toBeVisible();
  await expect(lib.getByTestId("artifact-card").first()).toContainText("Slice 3 rollout plan");
  await page.getByTestId("library-filter-data").click();
  await expect(lib.getByTestId("artifact-card")).toHaveCount(1);
  await expect(lib.getByTestId("artifact-card")).toContainText("Shadow latency by route");
  await page.getByTestId("library-filter-all").click();

  // A card opens the artifact as a tab beside the coordinator.
  await lib.getByTestId("artifact-card").filter({ hasText: "Slice 3 rollout plan" }).click();
  await expect(page).toHaveURL(/#\/p\/quark\/a\/slice-3-rollout-plan$/);
  const view = page.getByTestId("artifact-view");
  await expect(view.getByTestId("artifact-prose")).toContainText("Roll back with");
  await expect(page.getByTestId("panel-artifact-tab")).toContainText("Slice 3 rollout plan");
  await expect(page.getByTestId("coordinator-about")).toContainText("Slice 3 rollout plan");

  // An older version shows with its note and can be restored.
  await view.getByRole("combobox", { name: "Version" }).click();
  await page.getByRole("option", { name: "v1" }).click();
  await expect(view.getByTestId("artifact-old-version")).toContainText("version 1 of 2");
  await expect(view.getByTestId("artifact-prose")).not.toContainText("Roll back with");
  await view.getByTestId("artifact-restore").click();
  await expect(view.getByTestId("artifact-version").or(view.getByRole("combobox", { name: "Version" }))).toContainText("v3");
  await expect(view.getByTestId("artifact-old-version")).toHaveCount(0);

  // Expand shows it at full width in the Library; data reads as a sortable table.
  await view.getByTestId("artifact-expand").click();
  await expect(page).toHaveURL(/#\/p\/quark\/library\/slice-3-rollout-plan$/);
  await open(page, "#/p/quark/a/shadow-latency-by-route");
  const table = page.getByTestId("artifact-table");
  await expect(table.locator("tbody tr")).toHaveCount(3);
  await table.getByRole("button", { name: "p95_ms" }).click();
  await expect(table.locator("tbody tr").first()).toContainText("/v1/events");
});

test("library: pin and archive from the artifact", async ({ page }) => {
  await open(page, "#/p/quark/a/release-board");
  const view = page.getByTestId("artifact-view");
  await expect(view.getByTestId("artifact-frame")).toBeVisible();
  await view.getByTestId("artifact-pin").click();
  await expect(view.getByTestId("artifact-pin")).toHaveAttribute("aria-pressed", "true");
  await view.getByTestId("artifact-archive").click();
  await expect(view.getByTestId("artifact-archive")).toHaveText(/Bring back/);
  await open(page, "#/p/quark/library");
  await expect(page.getByTestId("artifact-card").filter({ hasText: "Release board" })).toHaveCount(0);
  await page.getByTestId("library-archived").click();
  await expect(page.getByTestId("artifact-card").filter({ hasText: "Release board" })).toBeVisible();
});
