// Runtimes that are being deleted, against a small fake of Quark Cloud's API:
// Deleting is calm, Try again and deletes answer 502/404 plainly, an org being
// deleted shows which runtimes it waits for, and only a Quark Cloud administrator
// can remove a deleting runtime anyway.
import { expect, test } from "@playwright/test";
import { findOverflows } from "./overflow";

import { fake } from "./deletingFake";

test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

test("Usage shows a deleting runtime calmly, with no word of failure before the first try", async ({ page }) => {
  await fake(page, { attempts: 0 });
  await page.goto("/console/usage?org=org_1");
  const row = page.getByTestId("usage-row").filter({ hasText: "Matt" });
  await expect(row).toContainText("Deleting");
  await expect(page.getByTestId("usage-problem").first()).toContainText("This runtime is being deleted.");
  await expect(page.getByTestId("usage-problem").first()).not.toContainText("keeps trying");
  await expect(page.getByTestId("usage-problem").first()).not.toContainText("Last try");
});

test("Usage after a failed try says Quark Cloud keeps trying, with the last try", async ({ page }) => {
  await fake(page, { attempts: 2 });
  await page.goto("/console/usage?org=org_1");
  await expect(page.getByTestId("usage-problem").first()).toContainText("Quark Cloud keeps trying");
  await expect(page.getByTestId("usage-problem").first()).toContainText("Last try was");
  await page.getByTestId("usage-row").filter({ hasText: "Matt" }).getByTestId("usage-open").click();
  await expect(page.getByTestId("usage-drawer")).toBeVisible();
  await expect(page.getByTestId("runtime-retry-delete")).toBeVisible();
  await expect(page.getByTestId("runtime-delete")).toHaveCount(0);
});

test("Try again with 502 says it is not finished yet and Quark Cloud keeps trying", async ({ page }) => {
  await fake(page, { attempts: 1, deleteStatus: 502 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Matt" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-retry-delete").click();
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("isn't deleted yet");
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("keeps trying");
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("and you can try again");
  await expect(page.getByTestId("usage-row").filter({ hasText: "Matt" })).toContainText("Deleting");
});

test("Try again with 204 makes the runtime disappear", async ({ page }) => {
  await fake(page, { attempts: 1, deleteStatus: 204 });
  await page.goto("/console/usage?org=org_1");
  await expect(page.getByTestId("usage-row")).toHaveCount(2);
  await page.getByTestId("usage-row").filter({ hasText: "Matt" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-retry-delete").click();
  await expect(page.getByTestId("usage-row")).toHaveCount(1);
});

test("delete with 502 closes the dialog and says the deletion has begun", async ({ page }) => {
  await fake(page, { deleteStatus: 502 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Priya" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-delete").click();
  await page.getByTestId("delete-runtime-typed").fill("Priya Shah");
  await page.getByTestId("delete-runtime-action").click();
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("is being deleted");
  // Still on the first ask: no failed try yet, so no "try again".
  await expect(page.getByTestId("usage-deleting-notice")).not.toContainText("try again");
  await expect(page.getByTestId("delete-runtime")).toHaveCount(0);
  await expect(page.getByTestId("usage-row").filter({ hasText: "Priya" })).toContainText("Deleting");
});

test("delete with 502 after a failed try says you can try again", async ({ page }) => {
  await fake(page, { attempts: 1, deleteStatus: 502 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Priya" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-delete").click();
  await page.getByTestId("delete-runtime-typed").fill("Priya Shah");
  await page.getByTestId("delete-runtime-action").click();
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("is being deleted");
  await expect(page.getByTestId("usage-deleting-notice")).toContainText("and you can try again");
});

test("one person with an old runtime being deleted and a new one: Open Quark leads to the new one", async ({ page }) => {
  await fake(page, { attempts: 1, samePerson: true });
  await page.goto("/console/usage?org=org_1");
  await expect(page.getByTestId("usage-row")).toHaveCount(2);
  await expect(page.getByTestId("usage-row").first()).toContainText("Running");
  await expect(page.getByTestId("usage-row").nth(1)).toContainText("Deleting");
  await page.goto("/console/?org=org_1");
  await page.getByTestId("open-quark").click();
  await expect.poll(() => page.url()).toContain("/dp/dp_new/");
});

test("Projects shows Deleting calmly and hides Open for it, but not for the other project", async ({ page }) => {
  await fake(page, { attempts: 1, samePerson: true });
  await page.goto("/console/projects?org=org_1");
  await expect(page.getByTestId("projects")).toBeVisible();
  await expect(page.getByTestId("project").first()).toContainText("Deleting");
  await expect(page.getByRole("link", { name: "Open New project" })).toHaveCount(1);
  await expect(page.getByRole("link", { name: "Open Deleting project" })).toHaveCount(0);
});

test("Home hides Open for a project on a deleting runtime, but not for the other one", async ({ page }) => {
  await fake(page, { attempts: 1, samePerson: true });
  await page.goto("/console/?org=org_1");
  await expect(page.getByTestId("home-projects-list")).toBeVisible();
  await expect(page.getByRole("link", { name: "Open New project" })).toHaveCount(1);
  await expect(page.getByRole("link", { name: "Open Deleting project" })).toHaveCount(0);
});

test("Updates shows Deleting with no Upgrade button", async ({ page }) => {
  await fake(page, { attempts: 1 });
  await page.goto("/console/updates?org=org_1");
  await expect(page.getByTestId("updates-runtimes")).toBeVisible();
  await expect(page.getByTestId("updates-row-dp_old")).toContainText("Deleting");
  await expect(page.getByTestId("updates-upgrade-dp_old")).toHaveCount(0);
});

test("org delete with 502 shows the org being deleted and which runtimes it waits for", async ({ page }) => {
  await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toContainText("is being deleted");
  await expect(page.getByTestId("org-deleting")).toContainText("dp_old runtime");
  await expect(page.getByTestId("delete-org")).toHaveCount(0);
});

test("org deletion finishing in the background leaves Settings for the other org, with a toast", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  controls.orgGone = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("ui-toast")).toContainText("Apptio is deleted");
  await expect(page.getByTestId("home")).toBeVisible();
  await expect(page.getByTestId("org-name")).toHaveText("Other");
  await expect(page.getByTestId("org-deleting")).toHaveCount(0);
});

test("a failed refresh in between keeps the page saying being deleted, and it still finishes", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  // One 502 and one 403 among the next org requests: neither is "gone".
  controls.failNext = [502, 403];
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  controls.orgGone = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("ui-toast")).toContainText("Apptio is deleted");
  await expect(page.getByTestId("org-name")).toHaveText("Other");
});

test("a hidden Settings page asks nothing until it is visible again", async ({ page }) => {
  await page.clock.install();
  await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  const seen: string[] = [];
  page.on("request", (r) => { if (r.url().includes("/v1/orgs/org_1/")) seen.push(r.url()); });
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { get: () => "hidden", configurable: true });
  });
  await page.clock.runFor(31_000);
  expect(seen).toEqual([]);
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { get: () => "visible", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect.poll(() => seen.length).toBeGreaterThan(0);
});

test("removed from the org with a failed first load shows the error, not a deletion", async ({ page }) => {
  const controls = await fake(page, {});
  controls.forbidMembers = true;
  controls.dropMeAfterFirst = true;
  await page.goto("/console/settings?org=org_1");
  await expect(page.getByText("Org settings didn't load.")).toBeVisible();
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
  await expect(page).toHaveURL(/\/console\/settings/);
});

test("after a 502, a failed runtimes refresh keeps Delete away until the org finishes", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  // The runtimes request just after the 502 fails: the wait must hold.
  controls.failNext = [500];
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  await expect(page.getByTestId("delete-org")).toHaveCount(0);
  controls.orgGone = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("ui-toast")).toContainText("Apptio is deleted");
  await expect(page.getByTestId("org-name")).toHaveText("Other");
});

test("the runtime page for a runtime that never loaded keeps its error and the way back", async ({ page }) => {
  const controls = await fake(page, { attempts: 1 });
  controls.runtimeGone = true;
  await page.goto("/console/instance/fleet/dp_old?org=org_1");
  await expect(page.getByText("The runtime didn't load.")).toBeVisible();
  await expect(page.getByTestId("runtime-fleet")).toBeVisible();
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
  await expect(page).toHaveURL(/fleet\/dp_old/);
});

test("a shown runtime that is then 404 leaves for the fleet, with a toast", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { attempts: 1 });
  await page.goto("/console/instance/fleet/dp_old?org=org_1");
  await expect(page.getByTestId("runtime-deleting")).toBeVisible();
  controls.runtimeGone = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("ui-toast")).toContainText("Matt's runtime is deleted.");
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
});

test("a 404 arriving after leaving the runtime page does nothing", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { attempts: 1 });
  await page.goto("/console/instance/fleet/dp_old?org=org_1");
  await expect(page.getByTestId("runtime-deleting")).toBeVisible();
  controls.runtimeGone = true;
  controls.runtimeDelayMs = 300;
  await page.clock.runFor(31_000);
  await page.getByTestId("runtime-fleet").click();
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
  await page.waitForTimeout(600);
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
});

test("a failed runtimes refresh in Updates keeps the rows", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { attempts: 1 });
  await page.goto("/console/updates?org=org_1");
  await expect(page.getByTestId("updates-row-dp_old")).toBeVisible();
  controls.failNext = [502];
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("updates-row-dp_old")).toBeVisible();
  await expect(page.getByTestId("updates-runtimes")).toBeVisible();
});

test("a slow me() answering after leaving Settings does nothing", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { orgDeleteStatus: 502 });
  let slow = false, asked = 0;
  await page.route("**/v1/me", async (r) => { if (slow) { asked++; await new Promise((x) => setTimeout(x, 1500)); } return r.fallback(); });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  controls.orgGone = true; slow = true;
  await page.clock.runFor(31_000);
  await expect.poll(() => asked).toBeGreaterThan(0);
  await page.getByTestId("nav-people").click();
  await expect(page.getByTestId("org-settings")).toHaveCount(0);
  const before = page.url();
  await page.waitForTimeout(2500);
  await expect(page).toHaveURL(before);
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
});

test("an empty runtime list keeps waiting for the org, then the org gone leaves", async ({ page }) => {
  await page.clock.install();
  const controls = await fake(page, { orgDeleteStatus: 502 });
  await page.goto("/console/settings?org=org_1");
  await page.getByTestId("delete-org").click();
  await page.getByTestId("delete-org-dialog-typed").fill("Apptio");
  await page.getByTestId("delete-org-dialog-action").click();
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  // The last runtime is marked deleted, but the org is still listed.
  controls.emptyRuntimes = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("org-deleting")).toBeVisible();
  await expect(page.getByTestId("delete-org")).toHaveCount(0);
  await expect(page.getByTestId("ui-toast")).toHaveCount(0);
  controls.orgGone = true;
  await page.clock.runFor(31_000);
  await expect(page.getByTestId("ui-toast")).toContainText("Apptio is deleted");
  await expect(page.getByTestId("org-name")).toHaveText("Other");
});

test("an administrator sees Remove from Quark Cloud anyway once a try has failed", async ({ page }) => {
  await fake(page, { attempts: 1 });
  await page.goto("/console/instance/fleet?org=org_1");
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toBeVisible();
  await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
  const dialog = page.getByTestId("remove-anyway");
  await expect(dialog).toContainText("cannot be undone");
  await expect(dialog).toContainText("coordinator host");
  await expect(dialog).toContainText("worker hosts");
  await expect(dialog).toContainText("encrypted secrets");
  await expect(dialog).toContainText("Matt");
  await expect(dialog).toContainText("Apptio");
  await expect(dialog).toHaveClass(/ph-no-capture/);
  await expect(page.getByTestId("remove-anyway-action")).toBeDisabled();
  await page.getByTestId("remove-anyway-typed").fill("dp_wrong");
  await expect(page.getByTestId("remove-anyway-action")).toBeDisabled();
  await page.getByTestId("remove-anyway-typed").fill("dp_old");
  await expect(page.getByTestId("remove-anyway-action")).toBeEnabled();
  await page.getByTestId("remove-anyway-action").click();
  await expect(page.getByTestId("remove-anyway")).toHaveCount(0);
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toHaveCount(0);
  await expect(page.getByTestId("fleet-runtime-link")).toHaveCount(1);
});

test("an administrator does not see the removal with 0 tries", async ({ page }) => {
  await fake(page, { attempts: 0 });
  await page.goto("/console/instance/fleet?org=org_1");
  await expect(page.getByTestId("fleet-runtime").first()).toContainText("Deleting");
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toHaveCount(0);
});

for (const [label, removeStatus, removeCode, word] of [
  ["confirm_mismatch", 400, "confirm_mismatch", "isn't the Cluster's id"],
  ["delete_not_attempted", 409, "delete_not_attempted", "No try to delete it has failed yet"],
  ["forbidden", 403, "forbidden", "Only a Quark Cloud administrator"],
] as const) {
  test(`removal ${label} gets a plain sentence and stays open`, async ({ page }) => {
    await fake(page, { attempts: 1, removeStatus, removeCode });
    await page.goto("/console/instance/fleet?org=org_1");
    await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
    await page.getByTestId("remove-anyway-typed").fill("dp_old");
    await page.getByTestId("remove-anyway-action").click();
    await expect(page.getByTestId("remove-anyway")).toContainText(word);
  });
}

test("removal 409 not_deleting loads the page again", async ({ page }) => {
  await fake(page, { attempts: 1, removeStatus: 409, removeCode: "not_deleting" });
  await page.goto("/console/instance/fleet?org=org_1");
  await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
  await page.getByTestId("remove-anyway-typed").fill("dp_old");
  await page.getByTestId("remove-anyway-action").click();
  await expect(page.getByTestId("remove-anyway")).toHaveCount(0);
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toHaveCount(0);
});

test("an org administrator who is not a Quark Cloud administrator does not see the fleet", async ({ page }) => {
  await fake(page, { attempts: 1, deploymentAdmin: false });
  await page.goto("/console/instance/fleet?org=org_1");
  await expect(page.getByTestId("home")).toBeVisible();
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toHaveCount(0);
});

test("the runtime page shows Deleting, and no memory change", async ({ page }) => {
  await fake(page, { attempts: 1 });
  await page.goto("/console/instance/fleet/dp_old?org=org_1");
  await expect(page.getByTestId("runtime-state")).toContainText("Deleting");
  await expect(page.getByTestId("runtime-deleting")).toHaveText("This runtime is being deleted.");
  await expect(page.getByTestId("runtime-memory-change")).toHaveCount(0);
});

test("1024px with long names: the removal dialog stays inside its box", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await fake(page, { attempts: 1, longNames: true });
  await page.goto("/console/instance/fleet?org=org_1");
  await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
  await expect(page.getByTestId("remove-anyway")).toBeVisible();
  await expect(await findOverflows(page)).toEqual([]);
});

test("0 tries: no Try again, no Last try row, and no attention count", async ({ page }) => {
  await fake(page, { attempts: 0 });
  await page.goto("/console/usage?org=org_1");
  await expect(page.getByTestId("usage-row").filter({ hasText: "Matt" })).toContainText("Deleting");
  await expect(page.getByTestId("stat-awake")).not.toContainText("needs attention");
  await page.getByTestId("usage-row").filter({ hasText: "Matt" }).getByTestId("usage-open").click();
  await expect(page.getByTestId("usage-drawer")).toBeVisible();
  await expect(page.getByTestId("runtime-retry-delete")).toHaveCount(0);
  await expect(page.getByTestId("usage-retry-delete")).toHaveCount(0);
  await expect(page.getByTestId("usage-drawer")).not.toContainText("Last try");
});

test("0 tries: Home shows no need for the deleting runtime", async ({ page }) => {
  await fake(page, { attempts: 0 });
  await page.goto("/console/?org=org_1");
  await expect(page.getByTestId("home")).toBeVisible();
  await expect(page.getByTestId("home-projects-list")).toBeVisible();
  await expect(page.getByTestId("need-runtime-dp_old")).toHaveCount(0);
});

test("1 try: Home shows the deleting runtime as a need", async ({ page }) => {
  await fake(page, { attempts: 1 });
  await page.goto("/console/?org=org_1");
  await expect(page.getByTestId("need-runtime-dp_old")).toBeVisible();
});

test("the notice goes away once a later Try again succeeds", async ({ page }) => {
  const controls = await fake(page, { attempts: 1, deleteStatus: 502 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Matt" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-retry-delete").click();
  await expect(page.getByTestId("usage-deleting-notice")).toBeVisible();
  controls.deleteStatus = 204;
  await page.getByTestId("runtime-retry-delete").click();
  await expect(page.getByTestId("usage-row")).toHaveCount(1);
  await expect(page.getByTestId("usage-deleting-notice")).toHaveCount(0);
});

test("delete with another error stays in the dialog, not behind it", async ({ page }) => {
  await fake(page, { deleteStatus: 500 });
  await page.goto("/console/usage?org=org_1");
  await page.getByTestId("usage-row").filter({ hasText: "Priya" }).getByTestId("usage-open").click();
  await page.getByTestId("runtime-delete").click();
  await page.getByTestId("delete-runtime-typed").fill("Priya Shah");
  await page.getByTestId("delete-runtime-action").click();
  await expect(page.getByTestId("delete-runtime")).toBeVisible();
  await expect(page.getByTestId("delete-runtime")).toContainText("didn't work");
  await expect(page.getByTestId("usage-deleting-notice")).toHaveCount(0);
});

test("removal 404 loads the page again", async ({ page }) => {
  await fake(page, { attempts: 1, removeStatus: 404, removeCode: "not_found" });
  await page.goto("/console/instance/fleet?org=org_1");
  await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
  await page.getByTestId("remove-anyway-typed").fill("dp_old");
  await page.getByTestId("remove-anyway-action").click();
  await expect(page.getByTestId("remove-anyway")).toHaveCount(0);
  await expect(page.getByTestId("fleet-tree")).toBeVisible();
  await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toHaveCount(0);
});

test("nothing from the removal dialog reaches the analytics host", async ({ page }) => {
  const { startFakePostHog, waitForEvent, eventCount, eventsOf } = await import("./fakePostHog");
  const fakePostHog = await startFakePostHog();
  try {
    const { presentAsRealBrowser } = await import("./fakePostHog");
    await presentAsRealBrowser(page);
    await page.route("**/*posthog.com/**", (r) => r.abort());
    // PostHog from the vite origin to the fake host on another loopback port is
    // blocked as private-network access, so forward its paths same-origin.
    await page.route((u) => u.port === "1421" && ["/array/", "/flags/", "/e/", "/s/", "/decide/"].some((p) => u.pathname.startsWith(p)), async (r) => {
      const u = new URL(r.request().url());
      const res = await fetch(`${fakePostHog.url}${u.pathname}${u.search}`, { method: r.request().method(), body: r.request().method() === "GET" ? undefined : r.request().postDataBuffer() });
      return r.fulfill({ status: res.status, headers: { "content-type": res.headers.get("content-type") ?? "application/json" }, body: Buffer.from(await res.arrayBuffer()) });
    });
    await fake(page, { attempts: 1, telemetry: { host: "http://127.0.0.1:1421", key: "phc_test_key" } });
    await page.goto("/console/usage?org=org_1");
    await expect(page.getByTestId("usage")).toBeVisible();
    await waitForEvent(fakePostHog, "$pageview");
    // Into the app, without a reload: telemetry started on Usage stays running.
    await page.getByTestId("nav-instance").click();
    await page.getByTestId("nav-instance-fleet").click();
    await expect(page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway")).toBeVisible();
    // Control: an ordinary click on the fleet page reaches the fake host.
    // The id check runs from this first control click, opening click included.
    const windowStart = await page.evaluate(() => new Date().toISOString());
    const autoBefore = eventCount(fakePostHog, "$autocapture");
    await page.getByTestId("instance-refresh").click();
    await waitForEvent(fakePostHog, "$autocapture", autoBefore + 1);
    await page.getByTestId("fleet-runtime").first().getByTestId("fleet-remove-anyway").click();
    await expect(page.getByTestId("remove-anyway")).toBeVisible();
    // When the dialog opened, in the page's clock: events at or after this are
    // the dialog's. PostHog batches, so a text snapshot would mix in the
    // trigger click, which is outside the dialog.
    const dialogOpenedAt = await page.evaluate(() => new Date().toISOString());
    await page.getByRole("textbox", { name: "Cluster id", exact: true }).click();
    await page.getByTestId("remove-anyway-id-copy").click();
    await page.getByTestId("remove-anyway-typed").click();
    await page.getByTestId("remove-anyway-typed").fill("dp_old");
    await page.getByTestId("remove-anyway-keep").click();
    await expect(page.getByTestId("remove-anyway")).toHaveCount(0);
    // Control again, after the dialog is closed.
    const autoAfterDialog = eventCount(fakePostHog, "$autocapture");
    await page.getByTestId("instance-refresh").click();
    await waitForEvent(fakePostHog, "$autocapture", autoAfterDialog + 1);
    // Every event captured from the dialog opening on carries none of it.
    const sinceDialog: string[] = [];
    for (const r of fakePostHog.requests) {
      if (!r.path.startsWith("/e/")) continue;
      // An event without a timestamp counts as inside the window.
      for (const e of eventsOf(r.body)) if (!e.timestamp || e.timestamp >= dialogOpenedAt) sinceDialog.push(JSON.stringify(e));
    }
    expect(sinceDialog.length).toBeGreaterThan(0);
    const sentSinceDialog = sinceDialog.join("\n");
    expect(sentSinceDialog).not.toContain("dp_old");
    expect(sentSinceDialog).not.toContain("Matt");
    expect(sentSinceDialog).not.toContain("Apptio");
    // The Cluster's id, from the first control click on: the opening click
    // carries the button's attributes, so its data-testid must not hold the id.
    const inWindow: string[] = [];
    for (const r of fakePostHog.requests) {
      if (!r.path.startsWith("/e/")) continue;
      // An event without a timestamp counts as inside the window.
      for (const e of eventsOf(r.body)) if (!e.timestamp || e.timestamp >= windowStart) inWindow.push(JSON.stringify(e));
    }
    expect(inWindow.length).toBeGreaterThan(0);
    expect(inWindow.join("\n")).not.toContain("dp_old");
  } finally {
    await fakePostHog.close();
  }
});
