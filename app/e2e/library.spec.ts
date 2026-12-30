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

test("library: compare versions, and edit with a refusal when someone published meanwhile", async ({ page, request }) => {
  await open(page, "#/p/quark/a/slice-3-rollout-plan");
  const view = page.getByTestId("artifact-view");
  await expect(view.getByTestId("artifact-prose")).toBeVisible();

  // Compare shows what the newest version changed since the one before.
  await view.getByTestId("artifact-compare-toggle").click();
  const diff = view.getByTestId("artifact-compare");
  await expect(diff.getByTestId("diff-view")).toContainText("Roll back with");
  await view.getByTestId("artifact-compare-toggle").click();

  // Edit, then someone publishes before you save: the save is refused and your text stays.
  await view.getByTestId("artifact-edit").click();
  const box = view.getByRole("textbox", { name: /^Edit / });
  await expect(box).toHaveValue(/Slice 3 rollout plan/);
  const current = Number((await view.getByRole("combobox", { name: "Version" }).textContent())?.match(/v(\d+)/)?.[1]);
  await box.fill("# Slice 3 rollout plan\n\nMy edit.\n");
  const pub = await request.post(`http://127.0.0.1:7392/v1/projects/quark/artifacts/slice-3-rollout-plan/versions?name=plan.md&base=${current}`, { data: "# Theirs\n" });
  expect(pub.status()).toBe(201);
  await view.getByTestId("artifact-save").click();
  await expect(view.getByTestId("artifact-stale")).toBeVisible();
  await expect(box).toHaveValue(/My edit\./);
  await view.getByTestId("artifact-save-over").click();
  await expect(view.getByTestId("artifact-editor")).toHaveCount(0);
  await expect(view.getByTestId("artifact-prose")).toContainText("My edit.");
});

test("library: a page runs live in the sandbox with no network, and a Mermaid diagram draws", async ({ page }) => {
  await open(page, "#/p/quark/a/release-board");
  const frame = page.getByTestId("artifact-frame");
  await expect(frame).toHaveAttribute("data-live", "true");
  await expect(frame).toHaveAttribute("sandbox", "allow-scripts");
  await expect(frame).toHaveAttribute("src", /^http:\/\/127\.0\.0\.1:7393\/quark\//);
  // Its script runs, and its request to the daemon is refused.
  await expect(page.frameLocator('[data-testid="artifact-frame"]').locator("#net")).toHaveText("no network");

  await open(page, "#/p/quark/a/dispatch-flow");
  const diagram = page.getByTestId("artifact-diagram");
  await expect(diagram).toBeVisible();
  await expect(diagram).toHaveAttribute("src", /^blob:/);
  expect(await diagram.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBeGreaterThan(50);
});

test("library: Download saves a page's file instead of opening its source (issue 407)", async ({ page }) => {
  // The desktop shell's save dialog, stood in for: it must get the page's bytes and name.
  await page.addInitScript(() => {
    (window as any).__quarkSaved = [];
    (window as any).__quarkSaveFile = async (name: string, bytes: Uint8Array) => {
      (window as any).__quarkSaved.push({ name, text: new TextDecoder().decode(bytes) });
    };
  });
  await open(page, "#/p/quark/a/release-board");
  await expect(page.getByTestId("artifact-frame")).toHaveAttribute("data-live", "true");
  const before = page.url();
  await page.getByTestId("artifact-download").click();
  await expect.poll(() => page.evaluate(() => (window as any).__quarkSaved.length)).toBe(1);
  const saved = await page.evaluate(() => (window as any).__quarkSaved[0]);
  expect(saved.name).toBe("board.html");
  expect(saved.text).toMatch(/^<!doctype html><h1>Release board<\/h1>/);
  expect(page.url()).toBe(before);
});

test("library: in a plain browser, Download saves the file too", async ({ page }) => {
  await open(page, "#/p/quark/a/release-board");
  await expect(page.getByTestId("artifact-frame")).toHaveAttribute("data-live", "true");
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByTestId("artifact-download").click()]);
  expect(download.suggestedFilename()).toBe("board.html");
  const body = await (await download.createReadStream()).toArray();
  expect(Buffer.concat(body).toString()).toContain("<h1>Release board</h1>");
});

test("library: the inline Download link saves a binary artifact byte for byte", async ({ page, request }) => {
  const file = "download-fixture.bin";
  const bytes = Buffer.from([0, 1, 128, 255]);
  const published = await request.post(`http://127.0.0.1:7392/v1/projects/quark/artifacts?name=${file}&slug=download-fixture`, { data: bytes });
  expect(published.status()).toBe(201);
  await open(page, "#/p/quark/a/download-fixture");
  const link = page.getByTestId("artifact-file").getByRole("link", { name: "Download" });
  const before = page.url();
  const [download] = await Promise.all([page.waitForEvent("download"), link.click()]);
  expect(download.suggestedFilename()).toBe(file);
  expect(Buffer.concat(await (await download.createReadStream()).toArray())).toEqual(bytes);
  expect(page.url()).toBe(before);
});

test("library: comment on selected words; Quark edits the spot as a new version, then undo and resolve", async ({ page }) => {
  // Expanded, the threads sit in the margin beside the artifact.
  await open(page, "#/p/quark/library/shadow-latency-by-route");
  const view = page.getByTestId("artifact-view");
  await expect(view.getByTestId("artifact-table")).toBeVisible();
  const margin = view.getByTestId("comment-margin");
  await expect(margin.getByTestId("threads-empty")).toBeVisible();

  // Selected words get a Comment chip; it opens a new thread quoting them. One button, no recipient.
  await view.getByRole("cell", { name: "/v1/events", exact: true }).selectText();
  await page.getByTestId("thread-tip").click();
  const fresh = margin.getByTestId("thread-new");
  await expect(fresh.getByTestId("thread-quote")).toHaveText("/v1/events");
  await fresh.getByRole("textbox", { name: "Comment" }).fill("Rename it to the full path");
  await fresh.getByTestId("thread-comment").click();

  // Quark answers at once and the change paints in place as version 2.
  const thread = margin.getByTestId("thread");
  await expect(thread).toHaveCount(1);
  await expect(thread.getByTestId("thread-state")).toHaveText("Done · v2");
  await expect(thread.getByTestId("thread-answer")).toContainText("revised it in place");
  await expect(view.getByRole("cell", { name: "/v1/events (revised)" })).toBeVisible();
  await expect(view.getByTestId("artifact-comment-count")).toHaveText("1");

  // Undo makes a new version without the change; the thread stays, answered.
  await thread.getByTestId("thread-undo").click();
  await expect(view.getByRole("cell", { name: "/v1/events", exact: true })).toBeVisible();
  await expect(thread.getByTestId("thread-state")).toHaveText("Answered");
  await expect(view.getByRole("combobox", { name: "Version" })).toContainText("v3");

  // Resolve folds it to one line under Resolved; Reopen brings it back.
  await thread.getByTestId("thread-resolve").click();
  await expect(margin.getByTestId("thread")).toHaveCount(0);
  await expect(margin.getByTestId("threads-resolved")).toContainText("1 resolved thread folded");
  await expect(view.getByTestId("artifact-comment-count")).toHaveCount(0);
  await margin.getByText("1 resolved thread folded").click();
  await margin.getByTestId("thread-reopen").click();
  await expect(margin.getByTestId("thread")).toHaveCount(1);
});

test("library: a question waits for you, a reply answers it; pages take pins", async ({ page }) => {
  await open(page, "#/p/quark/library/slice-3-rollout-plan");
  const view = page.getByTestId("artifact-view");
  await expect(view.getByTestId("artifact-prose")).toBeVisible();
  const margin = view.getByTestId("comment-margin");

  // Comment, then click an element: the thread is on it.
  await view.getByTestId("thread-start").click();
  await view.getByTestId("artifact-prose").locator("h1").first().click();
  const fresh = margin.getByTestId("thread-new");
  await expect(fresh.getByTestId("thread-quote")).toContainText("Element");
  await fresh.getByRole("textbox", { name: "Comment" }).fill("Should this live under FinOps?");
  await fresh.getByTestId("thread-comment").click();
  const thread = margin.getByTestId("thread").last();
  await expect(thread.getByTestId("thread-state")).toHaveText("Needs you");
  await expect(thread).toContainText("Element");
  await thread.getByTestId("thread-reply").click();
  await thread.getByRole("textbox", { name: "Reply" }).fill("No, keep it where it is");
  await thread.getByTestId("thread-send-reply").click();
  await expect(thread.getByTestId("thread-state")).toHaveText(/^Done/);

  // A page: the picker in the sandbox reports a pinned element to the app.
  await open(page, "#/p/quark/library/release-board");
  const frame = page.frameLocator('[data-testid="artifact-frame"]');
  await expect(frame.locator("#net")).toHaveText("no network");
  const pv = page.getByTestId("artifact-view");
  await pv.getByTestId("thread-start").click();
  await frame.locator("#net").click();
  const pin = pv.getByTestId("comment-margin").getByTestId("thread-new");
  await expect(pin.getByTestId("thread-quote")).toContainText("no network");
});

test("library: every project's artifacts in one place, as a list, and pins on Overview", async ({ page }) => {
  // The list view must not survive into the Overview load: drop it before any
  // page code can read it, on every load, rather than after a page has run.
  await page.addInitScript(() => localStorage.removeItem("quark.libraryView"));
  await open(page, "#/");
  await page.getByTestId("nav-libraries").click();
  await expect(page).toHaveURL(/#\/library$/);
  const lib = page.getByTestId("library");
  await expect(lib.getByTestId("artifact-card").first()).toBeVisible();
  // Cards name their project; search narrows them; the list view shows rows.
  const slice3 = lib.getByTestId("artifact-card").filter({ hasText: "Slice 3 rollout plan" });
  await expect(slice3.getByTestId("artifact-card-project")).toContainText("Quark MVP");
  await expect(slice3.getByTestId("artifact-card-project").locator("svg.project-icon")).toBeVisible();
  await expect(slice3).toContainText("Coordinator");
  await lib.getByLabel("Search the library").fill("latency");
  await expect(lib.getByTestId("artifact-card")).toHaveCount(1);
  await page.getByTestId("library-view-list").click();
  await expect(lib.getByTestId("artifact-row")).toHaveCount(1);
  await lib.getByTestId("artifact-row").click();
  await expect(page).toHaveURL(/#\/p\/quark\/a\/shadow-latency-by-route$/);

  // The project's Overview shows what is pinned.
  await open(page, "#/p/quark/overview");
  await expect(page.getByTestId("overview-pinned").getByTestId("artifact-card").first()).toContainText("Slice 3 rollout plan");
});
