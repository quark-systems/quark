import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

test("side chat: discuss a decision, get a cited answer, send a brief and see the status trail", async ({ page }) => {
  await open(page, "#/p/website/decisions");
  await page.getByTestId("decision-detail").getByTestId("discuss").click();

  // The side chat opens as a panel tab, anchored to the decision.
  const view = page.getByTestId("side-chat-view");
  await expect(view).toBeVisible();
  await expect(view.getByTestId("side-chat-anchor")).toContainText("Launch the new design behind a flag");

  await view.getByLabel("Message the side chat").fill("Why does this block the PR?");
  await view.getByLabel("Message the side chat").press("Enter");
  await expect(view.getByTestId("side-chat-user")).toContainText("Why does this block the PR?");
  const answer = view.getByTestId("side-chat-answer").last();
  await expect(answer).toContainText("Keep Safari support");

  // Send to coordinator drafts an editable brief; sending queues it and the main reports back.
  await view.getByTestId("send-to-coordinator").click();
  // The card shows at once that the brief is being written.
  await expect(view.getByTestId("brief-pending")).toContainText("Drafting");
  await expect(view.getByTestId("brief-ask")).toBeVisible();
  await expect(view.getByTestId("brief-pending")).toHaveCount(0);
  // How it goes is one choice beside Send, not tabs; the button says what it does.
  await expect(view.getByTestId("brief-send")).toHaveText(/^Send to /);
  await view.getByTestId("brief-intent").click();
  await page.getByRole("option", { name: "For context" }).click();
  await expect(view.getByTestId("brief-send")).toHaveText("Send as a note");
  await view.getByTestId("brief-intent").click();
  await page.getByRole("option", { name: "Do this" }).click();
  await view.getByTestId("brief-ask").fill("Fix the Safari regression with a worker.");
  await view.getByTestId("brief-send").click();
  const brief = view.getByTestId("side-chat-brief").last();
  await expect(brief).toContainText("Fix the Safari regression with a worker.");
  await expect(view).toContainText("Started a worker on it", { timeout: 10_000 });
  // The main transcript shows the brief as a card, not raw text.
  await expect(page.getByRole("region", { name: "Brief from a side chat" }).first()).toContainText("Fix the Safari regression with a worker.");
  await page.screenshot({ path: "test-results/side-chat.png" });
});

test("side chat: the answer streams in and an untitled chat names itself", async ({ page }) => {
  await open(page, "#/p/website");
  await page.getByTestId("panel-tab-chats").click();
  await page.getByTestId("new-side-chat").click();
  const view = page.getByTestId("side-chat-view");
  await expect(view.getByTestId("side-chat-title")).toHaveText("New side chat");

  await view.getByLabel("Message the side chat").fill("What broke the export?");
  await view.getByLabel("Message the side chat").press("Enter");
  // While it answers, the words so far show with a caret, before the finished answer replaces them.
  const live = view.getByTestId("side-chat-live");
  await expect(live).toContainText("From what the coordinator");
  await expect(live).toHaveCount(0, { timeout: 10_000 });
  await expect(view.getByTestId("side-chat-answer")).toContainText("keep Safari support");
  // The chat's first answer names it; the title writes itself in.
  await expect(view.getByTestId("side-chat-title")).toHaveText("Safari regression cause");
});
