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

test("quick ask: Ctrl+Shift+K asks about what is on screen and answers over it", async ({ page }) => {
  await open(page, "#/p/quark/prs");
  await page.getByTestId("pr-row").filter({ hasText: "Terminal sessions over tmux control mode" }).click();
  await expect(page.getByTestId("dock-about")).toContainText("Terminal sessions");
  const url = page.url();
  await page.keyboard.press("Control+Shift+K");
  const ask = page.getByTestId("quick-ask");
  const box = ask.getByLabel("Ask on the side");
  await expect(box).toBeFocused();
  await expect(ask.getByTestId("quick-ask-about")).toContainText("About Terminal sessions");
  await page.screenshot({ path: "test-results/quick-ask.png" });

  // Closed with a question half typed, it is still there.
  await box.fill("Is this safe to merge?");
  await page.keyboard.press("Escape");
  await expect(ask).toHaveCount(0);
  await page.keyboard.press("Control+Shift+K");
  await expect(box).toHaveValue("Is this safe to merge?");
  await box.press("Enter");
  await expect(ask.getByTestId("side-chat-anchor")).toContainText("Terminal sessions");
  await expect(ask.getByTestId("side-chat-answer")).toContainText("keep Safari support");
  await expect(ask.getByLabel("Message the side chat")).toBeFocused();
  expect(page.url()).toBe(url);
  await page.screenshot({ path: "test-results/quick-ask-answer.png" });

  await ask.getByTestId("quick-ask-open").click();
  await expect(ask).toHaveCount(0);
  await expect(page.getByTestId("project-panel").getByTestId("side-chat-view")).toContainText("Is this safe to merge?");
});

test("dock: Enter asks on the side, Ctrl+Enter sends to the coordinator", async ({ page }) => {
  const sent = async () => JSON.stringify(await (await fetch("http://127.0.0.1:7392/v1/coordinators/quark/messages")).json());
  await open(page, "#/p/quark/issues/qk-41");
  const dock = page.getByTestId("dock");
  await expect(dock.getByTestId("dock-about")).toContainText("Next-attention shortcut");
  await page.keyboard.press("Control+k");
  const box = dock.getByLabel("Ask on the side");
  await expect(box).toBeFocused();
  await box.fill("What would this touch?");
  await page.screenshot({ path: "test-results/dock.png" });
  await box.press("Enter");
  const ask = page.getByTestId("quick-ask");
  await expect(ask.getByTestId("side-chat-anchor")).toContainText("Next-attention shortcut");
  await expect(ask.getByTestId("side-chat-answer")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(ask).toHaveCount(0);
  await expect(box).toHaveValue("");
  expect(await sent()).not.toContain("What would this touch?");

  await box.fill("Start on this one next");
  await box.press("Control+Enter");
  await expect(dock.getByTestId("dock-note")).toContainText("the coordinator of");
  await expect.poll(sent).toContain("Start on this one next");
  expect(await sent()).toContain('About \\"Next-attention shortcut in the app\\"');
});

test("@ in the coordinator's box attaches a side chat's brief, drafted and checked first", async ({ page }) => {
  await open(page, "#/p/website");
  const chat = page.getByTestId("coordinator-chat");
  const box = chat.getByRole("textbox", { name: "Message the coordinator" });
  await box.fill("/side Is Postgres search enough for v1?");
  await box.press("Enter");
  await expect(page.getByTestId("side-chat-view").getByTestId("side-chat-answer")).toBeVisible();

  await box.fill("Start the index as we settled in ");
  await box.press("End");
  await box.pressSequentially("@Is Po");
  const menu = page.getByTestId("mention-menu");
  await expect(menu.getByRole("option").first()).toContainText("No brief yet");
  await page.screenshot({ path: "test-results/mention.png" });
  // Escape closes the list and keeps the text; it opens again for a new @.
  await box.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(box).toHaveValue("Start the index as we settled in @Is Po");
  for (let i = 0; i < 6; i++) await box.press("Backspace");
  await box.pressSequentially("@Is Po");
  await box.press("Enter");
  await expect(box).toHaveValue('Start the index as we settled in "Is Postgres search enough for v1?" ');

  // It has no brief, so one is drafted; the message waits for it, and it can be edited.
  const tray = chat.getByTestId("attached-briefs");
  await expect(tray).toContainText("Drafting");
  await expect(chat.getByRole("button", { name: "Send", exact: true })).toBeDisabled();
  await tray.getByTestId("attached-brief-ask").fill("Use Postgres search for v1");
  await page.screenshot({ path: "test-results/attached-brief.png" });
  // What is ready survives leaving the screen.
  await page.reload();
  await expect(tray.getByTestId("attached-brief-ask")).toHaveValue("Use Postgres search for v1");
  await box.press("Enter");
  await expect(tray).toHaveCount(0);
  const card = chat.getByTestId("transcript-brief").filter({ hasText: "Use Postgres search for v1" });
  await expect(card).toHaveCount(1);
  await expect(chat.locator(".tx-user").filter({ has: page.getByTestId("transcript-brief") }).last().locator(".tx-bubble")).toHaveText('Start the index as we settled in "Is Postgres search enough for v1?"');
  await expect(page.getByTestId("side-chat-view")).toContainText("Attached to your message to the coordinator");
  await page.screenshot({ path: "test-results/attached-sent.png" });

  // Up to date now: attached again, it goes as it was, with nothing to check, and can be taken off.
  await box.pressSequentially("@Is Po");
  await expect(menu.getByRole("option").first()).toContainText("up to date");
  await box.press("Enter");
  await expect(tray).toContainText("Brief sent");
  await tray.getByRole("button", { name: /^Remove the brief/ }).click();
  await expect(tray).toHaveCount(0);
});
