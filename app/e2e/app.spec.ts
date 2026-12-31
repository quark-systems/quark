import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);
/** Picks `option` in a dropdown (a Radix Select): opens it, then clicks the option by its words. */
const choose = async (page: import("@playwright/test").Page, trigger: import("@playwright/test").Locator, option: string) => {
  await trigger.click();
  await page.getByRole("option", { name: option, exact: true }).click();
};
// The open task's terminal text, read from the emulator's buffer: the WebGL renderer draws no DOM rows.
const terminalText = (page: import("@playwright/test").Page) => () =>
  page.evaluate(() => (window as any).__quark.terminalText(decodeURIComponent(location.hash.split("/")[2] ?? "")) ?? "");

test("creates a project and lands on its board", async ({ page }) => {
  // Stands in for the desktop app's system folder dialog.
  await page.addInitScript(() => { (window as any).__quarkPickFolder = async () => "/Users/matt/work/parser"; });
  await open(page, "#/new");
  // Repositories come from the daemon's gh login: type to filter, pick with the keyboard or the mouse.
  const find = page.getByRole("combobox", { name: "Find a repository" });
  await find.fill("quark");
  await expect(page.getByRole("listbox", { name: "Repositories" }).getByRole("option")).toHaveText([/quark-systems\/quark/, /quark-systems\/firstmate/, /quark-systems\/website/, /quark-systems\/old-prototype.*archived/]);
  await find.press("Enter");
  await find.fill("not a repo");
  await expect(page.getByRole("listbox")).toContainText("No repository matches");
  await find.fill("https://gitlab.com/acme/tools.git");
  await page.getByRole("option", { name: /Use https:\/\/gitlab.com\/acme\/tools.git/ }).click();
  await expect(page.getByRole("list", { name: "Chosen repositories" }).locator("li")).toHaveCount(2);
  await page.getByRole("button", { name: "Remove https://gitlab.com/acme/tools.git" }).click();
  await expect(page.getByRole("list", { name: "Chosen repositories" })).toContainText("quark-systems/quark");
  // The project takes its first repository's name until one is typed.
  await expect(page.getByPlaceholder("payments-api")).toHaveValue("quark");
  await page.getByPlaceholder("payments-api").fill("Parser rewrite");
  // The coordinator agent shows as a card; another one is a click away.
  await expect(page.getByTestId("np-agent")).toContainText("Claude Code");
  await page.getByText("Use another agent").click();
  // Bob cannot coordinate, so it is not offered; Pi is listed but not installed.
  await page.getByRole("combobox", { name: "Harness", exact: true }).click();
  await expect(page.getByRole("option")).toHaveText(["Claude Code 2.1.0", "Codex 0.50.0", "Pi (not installed)"]);
  await page.getByRole("option", { name: "Codex 0.50.0" }).click();
  await page.getByLabel("Model", { exact: true }).fill("gpt-5-codex");
  await page.getByRole("combobox", { name: "Effort", exact: true }).click();
  await page.getByRole("option", { name: "high" }).click();
  await page.getByText("More options").click();
  await page.locator("textarea[name=goal]").fill("Replace the hand-written parser.");
  await page.getByText("Low effort for small edits").click();
  await page.getByRole("button", { name: "Choose folder…" }).click();
  await expect(page.getByRole("button", { name: "Workspace path" })).toHaveText("/Users/matt/work/parser");
  await page.getByRole("button", { name: "Create project" }).click();

  await expect(page).toHaveURL(/#\/p\//);
  await expect(page.getByTestId("provision-bar")).toContainText("Cloning repositories");
  await expect(page.getByTestId("provision-bar")).toBeHidden();
  // A new project's empty conversation opens on the welcome, with what the coordinator has to work with.
  const welcome = page.getByTestId("welcome");
  await expect(welcome).toContainText("Welcome to Parser rewrite");
  // Quark may run on any machine, so its setup step never names one.
  await expect(welcome.getByTestId("welcome-setup")).toContainText("Tools and sign-ins");
  await expect(welcome).not.toContainText("Mac");
  await expect(welcome.getByTestId("welcome-sources")).toContainText("quark");
  await expect(welcome.getByTestId("welcome-sources")).toContainText("/Users/matt/work/parser");
  await welcome.getByRole("button", { name: "Get your bearings" }).click();
  const box = page.getByTestId("coordinator-chat").getByLabel("Message the coordinator");
  await expect(box).toHaveValue(/Look over this project's repositories/);
  await expect(box).toBeFocused();
  await box.press("Enter");
  await expect(welcome).toBeHidden();
  await expect(page.getByTestId("project-header")).toContainText("Parser rewrite");
  await page.getByTestId("nav-work").click();
  await expect(page.getByTestId("col-queued")).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Projects" })).toContainText("Parser rewrite");

  const created = await page.evaluate(async () => {
    const r = await fetch("http://127.0.0.1:7392/v1/projects");
    return (await r.json()).find((p: any) => p.name === "Parser rewrite");
  });
  expect(created).toMatchObject({
    goal: "Replace the hand-written parser.", repos: [{ url: "git@github.com:quark-systems/quark.git", name: "quark" }],
    agent_config: { harness: "codex", model: "gpt-5-codex", effort: "high" }, dispatch_preset: "light_trivial", delivery: "gated",
    status: "ready",
  });
});

test("the board updates live when the coordinator queues a task", async ({ page }) => {
  await open(page, "#/p/quark");
  await expect(page.getByTestId("connection")).toHaveText("connected");
  const chat = page.getByTestId("coordinator-chat");
  await expect(chat).toContainText("Dispatched two workers");
  await chat.getByLabel("Message the coordinator").fill("Add tests for the parser");
  await chat.getByLabel("Message the coordinator").press("Enter");
  // The message shows at once: pending until the coordinator's session records it,
  // which the demo daemon does within ~50ms, so it may already be recorded here.
  await expect(chat.locator(".msg", { hasText: "Add tests for the parser" }).last()).toBeVisible();
  await expect(chat).toContainText("I wrote a task contract and queued Add tests");
  await expect(chat.locator(".msg.pending")).toHaveCount(0);
  await page.getByTestId("nav-work").click();
  await expect(page.getByTestId("col-queued")).toContainText("Add tests for the parser");
});

test("coordinator chat: a message sent while the coordinator works waits, editable, until the step ends", async ({ page }) => {
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toHaveText("connected");
  const chat = page.getByTestId("coordinator-chat");
  const working = (on: boolean) => page.evaluate(async (on) => {
    await fetch("http://127.0.0.1:7392/mock/coordinators/website/working", { method: "POST", body: JSON.stringify({ working: on }) });
  }, on);
  await working(true);
  await expect(chat.getByTestId("coordinator-status")).toContainText(/working/i);
  const box = chat.getByLabel("Message the coordinator");
  await expect(chat.getByText("queues it until this step ends")).toBeVisible();
  await box.fill("Also check the footer links");
  await box.press("Enter");
  const queued = chat.locator(".msg.pending", { hasText: "Also check the footer links" });
  await expect(queued).toContainText("Queued: the coordinator reads it when this step ends");
  // Edit it in place while it waits.
  await queued.getByTestId("queued-edit-open").click();
  const edit = chat.getByLabel("Edit queued message");
  await edit.fill("Also check the footer and nav links");
  await edit.press("Enter");
  const edited = chat.locator(".msg.pending", { hasText: "Also check the footer and nav links" });
  await expect(edited).toContainText("Queued");
  // A second one, cancelled, never goes in.
  await box.fill("Never mind the nav");
  await box.press("Enter");
  const second = chat.locator(".msg.pending", { hasText: "Never mind the nav" });
  await second.getByTestId("queued-cancel").click();
  await expect(second).toHaveCount(0);
  // The step ends: the queued message goes in, after the reply to the step.
  await working(false);
  await expect(chat.locator(".msg.pending")).toHaveCount(0);
  const texts = await chat.locator(".tx-turn").allInnerTexts();
  const passed = texts.findLastIndex((t) => t.includes("The tests pass."));
  const sent = texts.findLastIndex((t) => t.includes("Also check the footer and nav links"));
  expect(sent).toBeGreaterThan(passed);
  await expect(chat).not.toContainText("Never mind the nav");
  const outbox = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/coordinators/website/outbox")).json());
  expect(outbox).toEqual([]);
});

test("coordinator chat: the conversation column follows the window's width, up to 760px", async ({ page }) => {
  await open(page, "#/p/website");
  const chat = page.getByTestId("coordinator-chat");
  const turn = chat.locator(".tx-turn").first();
  await expect(turn).toBeVisible();
  for (const width of [900, 1400, 2200]) {
    await page.setViewportSize({ width, height: 900 });
    // Measure the column and the log together inside the poll: crossing the
    // 960px breakpoint switches the layout in CSS before React re-renders,
    // so a log measured once can still be the old 280px column.
    await expect.poll(async () => {
      const log = (await chat.locator(".chat-log").boundingBox())!;
      const box = (await turn.boundingBox())!;
      const expected = Math.min(760, log.width - 32);
      return {
        wideEnough: Math.round(box.width) >= Math.floor(expected) - 16,
        centered: Math.abs((box.x - log.x) - (log.x + log.width - box.x - box.width)) < 20,
      };
    }).toEqual({ wideEnough: true, centered: true });
  }
});

test("coordinator header: every widget sits on one centerline, controls at one height", async ({ page }) => {
  await open(page, "#/p/website");
  const head = page.locator(".coord-head");
  await expect(head.getByTestId("context-meter")).toBeVisible();
  const boxes = await head.evaluate((h) => [...h.querySelectorAll(".coord-avatar, .coord-title, .coord-meter, .coord-status, .ui-btn, select")]
    .map((e) => e.getBoundingClientRect()).filter((r) => r.height > 0).map((r) => ({ mid: r.top + r.height / 2, h: r.height })));
  expect(boxes.length).toBeGreaterThanOrEqual(6);
  for (const b of boxes) expect(Math.abs(b.mid - boxes[0].mid)).toBeLessThanOrEqual(1);
  const controls = await head.evaluate((h) => [...h.querySelectorAll(".coord-meter, .coord-status, .ui-btn, select")]
    .map((e) => Math.round(e.getBoundingClientRect().height)).filter((x) => x > 0));
  expect(new Set(controls)).toEqual(new Set([28]));
});

test("drafts in message boxes survive leaving the view and reloading the app", async ({ page }) => {
  await open(page, "#/p/quark");
  const box = page.getByTestId("coordinator-chat").getByLabel("Message the coordinator");
  await box.fill("Half-written plan\nsecond line");
  await page.getByTestId("nav-work").click();
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await expect(page).toHaveURL(/#\/t\//);
  const steer = page.getByLabel("Message the worker");
  await steer.fill("Unsent note for the worker");
  // Quitting and relaunching the app reloads the page from the same storage.
  await page.reload();
  await expect(page.getByLabel("Message the worker")).toHaveValue("Unsent note for the worker");
  await open(page, "#/p/quark");
  await expect(page.getByTestId("coordinator-chat").getByLabel("Message the coordinator")).toHaveValue("Half-written plan\nsecond line");
  // Sending clears the draft for good. A send cut off by the reload gives the text back,
  // so wait for the daemon to take it before reloading.
  const sent = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/v1/coordinators/quark/messages"));
  await page.getByTestId("coordinator-chat").getByLabel("Message the coordinator").press("Enter");
  expect((await sent).ok()).toBe(true);
  await expect(page.getByTestId("coordinator-chat").getByLabel("Message the coordinator")).toHaveValue("");
  await page.reload();
  await expect(page.getByTestId("coordinator-chat").getByLabel("Message the coordinator")).toHaveValue("");
});

test("coordinator chat: workers started and questions asked show as cards", async ({ page }) => {
  await open(page, "#/p/quark");
  const chat = page.getByTestId("coordinator-chat");
  const cards = chat.getByTestId("coordinator-action");
  // Earlier tests share the demo daemon and may have queued more tasks.
  await expect(cards.filter({ hasText: "event-stream" })).toContainText("Started worker");
  await expect(cards.filter({ hasText: "terminals" })).toContainText("Started worker");
  const question = cards.filter({ hasText: "Asked you to decide" });
  await expect(question).toContainText("decision-records");
  await expect(question).toContainText("Keep decision records in docs/adr or in the wiki?");
  // An hour or more between turns opens a new stretch, marked with its time. The seeded turns
  // end 35 minutes ago; when midnight has passed since then, the previous journey's turn also
  // opens a new day.
  const newDay = new Date(Date.now() - 35 * 60_000).toDateString() !== new Date().toDateString();
  await expect(chat.getByRole("separator")).toHaveCount(newDay ? 2 : 1);
  // The decision opens in the project's Decisions tab, not the all-projects inbox.
  await question.getByRole("link", { name: "Open decision" }).click();
  await expect(page).toHaveURL(/#\/p\/quark\/decisions/);
});

test("coordinator chat: a question asked with ask_user shows as the decision, answerable in place", async ({ page }) => {
  await open(page, "#/p/website");
  const chat = page.getByTestId("coordinator-chat");
  const ask = chat.getByTestId("coordinator-ask");
  await expect(ask).toContainText("Asked you to decide");
  const card = ask.getByTestId("decision-card");
  await expect(card).toContainText("Launch the new design behind a flag, or replace the old site directly?");
  await expect(card.getByTestId("decision-meta")).toContainText("D-1 · asked by the coordinator");
  // One tap answers it; the inbox journey answers this one, so here it is only offered.
  await expect(card.getByRole("button", { name: "Behind a flag" })).toBeEnabled();
  await expect(card.getByRole("button", { name: "Replace directly" })).toBeEnabled();
});

test("coordinator chat: engine events show as one plain line, not raw XML", async ({ page }) => {
  await open(page, "#/p/quark");
  const chat = page.getByTestId("coordinator-chat");
  const events = chat.getByTestId("engine-event");
  await expect(events.filter({ hasText: "Routine project check" })).toHaveCount(1);
  const stale = events.filter({ hasText: "terminals stopped responding" });
  await expect(stale).toHaveCount(1);
  await expect(chat).not.toContainText("<task-notification>");
  // What the engine sent stays one click away.
  await stale.getByRole("button").click();
  await expect(stale).toContainText("Stop hook blocking error");
});

test("coordinator chat: a background job's end shows as a job card with its output one click away", async ({ page }) => {
  await open(page, "#/p/website");
  const chat = page.getByTestId("coordinator-chat");
  const jobs = chat.getByTestId("job-card");
  await expect(jobs).toHaveCount(2);
  const done = jobs.filter({ hasText: "Run the page checks" });
  await expect(done).toContainText("Finished");
  await expect(done).toContainText("ran 1m06s");
  const failed = jobs.filter({ hasText: "Build the preview deploy" });
  await expect(failed).toContainText("Failed");
  await expect(failed).toContainText("exit 1");
  await expect(chat).not.toContainText("[JOB NOTIFICATION]");
  await failed.getByRole("button").click();
  await expect(failed).toContainText("error: missing env PREVIEW_TOKEN");
});

test("coordinator header: its agent, a context meter, compaction settings and Compact now", async ({ page }) => {
  await open(page, "#/p/website");
  const chat = page.getByTestId("coordinator-chat");
  await expect(chat.getByTestId("coordinator-agent")).toContainText("Codex · gpt-5-codex · default effort");
  const meter = chat.getByTestId("context-meter");
  await expect(meter).toContainText(/\d+%/);
  await meter.click();
  const pop = page.getByTestId("context-popover");
  await expect(pop.getByTestId("context-line")).toContainText(/\d+k of 272k tokens/);
  await expect(pop.getByTestId("compaction-line")).toHaveText("Compacts when the context is 70% full (190k tokens), after a wrap up.");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/01-context-popover.png` });
  await pop.getByTestId("compact-now").click();
  // While it runs the conversation is busy and says so, like a live turn.
  const running = chat.getByTestId("transcript-compacting");
  await expect(running).toContainText("Compacting the conversation");
  await expect(chat.getByTestId("coordinator-status")).toContainText("Compacting");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/02-compacting.png` });
  const card = chat.getByTestId("transcript-compaction");
  await expect(card.getByTestId("compaction-facts")).toContainText(/Codex · asked to compact · at \d+k tokens/);
  await expect(running).toHaveCount(0);
  await expect(chat.getByTestId("coordinator-status")).not.toContainText("Compacting");
  await expect(pop.getByTestId("last-compaction")).toContainText("Last compacted");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/02-compacted.png` });
  await page.keyboard.press("Escape");
  // The summary is folded away, then browsable by section; it never shows as raw Markdown.
  await expect(card.getByTestId("compaction-section-body")).toHaveCount(0);
  await expect(chat).not.toContainText("## Overview");
  await card.getByTestId("compaction-toggle").click();
  await expect(card.getByTestId("compaction-section")).toHaveText(["Overview", "Goal", "User Intent", "Decisions", "Technical", "Status", "Next", "Appendix"]);
  await expect(card.getByTestId("compaction-section-body")).toContainText("Two workers are running");
  await card.getByRole("tab", { name: "Decisions" }).click();
  await expect(card.getByTestId("compaction-section-body")).toContainText("Inter for body text");
  if (process.env.SHOTS) await card.screenshot({ path: `${process.env.SHOTS}/03-compaction-card.png` });

  await page.getByTestId("nav-settings").click();
  await page.getByTestId("settings-nav-coordinator").click();
  await expect(page).toHaveURL(/#\/p\/website\/settings\/coordinator$/);
  const section = page.getByTestId("setting-compaction");
  await expect(section.getByRole("switch", { name: "Compact the coordinator automatically" })).toBeChecked();
  await section.getByTestId("settings-compaction-at").fill("50");
  await section.getByTestId("settings-compaction-save").click();
  await expect(section.getByTestId("settings-compaction-save")).toHaveCount(0);
  await expect(section.getByTestId("setting-changed")).toBeVisible();
  await section.getByRole("switch", { name: "Compact the coordinator automatically" }).click();
  await expect(section).toContainText("Off: the harness compacts on its own");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/03-settings.png` });
  await page.getByTestId("nav-conversation").click();
  await chat.getByTestId("context-meter").click();
  await expect(page.getByTestId("compaction-line")).toContainText("Automatic compaction is off.");
  const s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/website/settings")).json());
  expect(s.compaction).toEqual({ auto: false, at_percent: 50 });
});

test("settings: change the coordinator's agent, by handoff to another harness", async ({ page }) => {
  await open(page, "#/");
  const pid = await page.evaluate(async () => {
    const r = await fetch("http://127.0.0.1:7392/v1/projects", { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ name: "Switch test", repos: [{ url: "git@github.com:quark-systems/quark.git" }], agent_config: { harness: "codex", model: "gpt-5-codex" } }) });
    return (await r.json()).id as string;
  });
  await open(page, `#/p/${pid}/settings/coordinator`);
  const section = page.getByTestId("setting-agent");
  await expect(section).toContainText("codex");
  await section.getByTestId("change-agent").click();
  const form = section.getByTestId("change-agent-form");
  // The form starts on the coordinator's own harness; another one means a handoff.
  await expect(form).toContainText("keeps its conversation");
  await form.getByLabel("Harness").click();
  await page.getByRole("option", { name: "Claude Code" }).click();
  await expect(form).toContainText("writes a handoff");
  await form.getByLabel("Model", { exact: true }).fill("opus");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/04-change-agent.png` });
  await form.getByTestId("change-agent-save").click();
  const line = section.getByTestId("agent-switch");
  await expect(line).toHaveText("Changed from Codex, gpt-5-codex, default effort to Claude Code, opus, default effort, with a handoff.");
  await expect(section.locator("dd").first()).toHaveText("claude-code");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/05-changed.png` });
  // The same agent again is refused, with the daemon's reason.
  await section.getByTestId("change-agent").click();
  await form.getByLabel("Model", { exact: true }).fill("opus");
  await form.getByTestId("change-agent-save").click();
  await expect(form).toContainText("already runs this agent");
});

test("worker cards show the harness, its mark and how much the worker changed", async ({ page }) => {
  await open(page, "#/p/quark/work");
  const card = page.getByTestId("task-card").filter({ hasText: "Event stream" });
  await expect(card.getByRole("img", { name: "Claude Code" })).toBeVisible();
  await expect(card.getByTestId("card-diff")).toHaveText(/^\+\d+−\d+$/);
  // The model it runs and the branch it works on.
  await expect(card.getByTestId("card-model")).toHaveText("sonnet-5-5");
  await expect(card.getByTestId("card-branch")).toHaveText("claude/event-stream-resync");
  // An alias resolves to the harness's mark, and Codex draws its vendor mark rather than a monogram.
  await expect(page.getByTestId("task-card").filter({ hasText: "Decision records" }).getByRole("img", { name: "Cursor Agent" })).toBeVisible();
  const codex = page.getByTestId("task-card").filter({ hasText: "Terminal sessions" }).getByRole("img", { name: "Codex" });
  await expect(codex).toBeVisible();
  await expect(codex).not.toHaveClass(/harness-mono/);
  // A worker started with no model says so in its header rather than naming one.
  await page.getByTestId("task-card").filter({ hasText: "Decision records" }).click();
  await expect(page.getByTestId("task-model")).toHaveText(" · harness default");
  await page.goBack();
  // Queued work has no working copy, so no counts.
  await expect(page.getByTestId("task-card").filter({ hasText: "Harness registry trait" }).getByTestId("card-diff")).toHaveCount(0);
});

test("worker view: a transcript Quark can't read says so and leads to the terminal", async ({ page }) => {
  let availability = "unsupported";
  let entries: unknown[] = [];
  await page.route(/\/v1\/tasks\/[^/]+\/transcript\/status$/, (r) => r.fulfill({ json: { availability } }));
  await page.route(/\/v1\/tasks\/[^/]+\/transcript\?/, (r) => r.fulfill({ json: entries }));
  const show = async () => {
    await open(page, "#/p/quark/work");
    await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
    await page.getByTestId("worker-view").getByRole("tab", { name: "Transcript" }).click();
  };

  await show();
  const none = page.getByTestId("transcript-unsupported");
  await expect(none).toContainText("Transcript not available");
  await expect(none).toContainText(/Quark can't read .+ conversations\. Its terminal shows what it is doing\./);
  await expect(page.getByText("No transcript yet.")).toHaveCount(0);
  await none.getByRole("button", { name: "Open its terminal" }).click();
  await expect(page.getByTestId("terminal")).toBeVisible();

  availability = "unreadable";
  await page.reload();
  await show();
  await expect(page.getByTestId("transcript-unreadable")).toContainText(/Quark couldn't read this worker's .+ conversation\./);

  // What was read before stays, and says where it stops.
  entries = [{ id: 1, role: "assistant", text: "Reading the parser first.", ts: null, truncated: false, is_error: false }];
  await page.reload();
  await show();
  await expect(page.getByTestId("transcript")).toContainText("Reading the parser first.");
  await expect(page.getByTestId("transcript-stopped")).toContainText("The transcript stops here.");
});

test("worker view: terminal, steering, transcript, changes, cancel and relaunch", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await expect(page).toHaveURL(/#\/t\//);
  await expect(page.getByTestId("task-model")).toHaveText(" · claude-sonnet-5-5");

  // Terminal: the snapshot is drawn. It is view only until taken over; then typed keys echo back through the daemon.
  const term = page.getByTestId("terminal");
  const termText = terminalText(page);
  await expect.poll(termText).toContain("writing the failing test");
  await term.locator(".xterm").click();
  await page.keyboard.type("nope");
  await page.keyboard.press("Enter");
  await term.getByTestId("term-takeover").click();
  await expect(term.getByTestId("term-typing-note")).toBeVisible();
  await page.keyboard.type("ls -la");
  await page.keyboard.press("Enter");
  await expect.poll(termText).toContain("you typed: ls -la");
  // A repaint after a screenful of output (quarkd pruning old output) keeps the scrollback.
  await page.keyboard.type("flood");
  await page.keyboard.press("Enter");
  await expect.poll(termText).toContain("resynced");
  expect(await termText()).toContain("flood line 0");
  expect(await termText()).not.toContain("you typed: nope");
  await term.getByTestId("term-release").click();
  await expect(term.getByTestId("term-takeover")).toBeVisible();

  // Transcript shows history; steering lands in it.
  await page.getByTestId("worker-view").getByRole("tab", { name: "Transcript" }).click();
  const transcript = page.getByTestId("transcript");
  await expect(transcript).toContainText("The tests pass on the base");
  await page.getByLabel("Message the worker").fill("Please also cover the lagged receiver");
  await page.getByTestId("worker-composer").getByRole("button", { name: "Send" }).click();
  await expect(page.getByTestId("worker-composer").getByRole("status")).toHaveText("Delivered to the worker's inbox");
  await expect(transcript).toContainText("Please also cover the lagged receiver");
  await expect(transcript).toContainText("Adjusting the plan");

  // Changes: file list and the selected file's diff.
  await page.getByRole("tab", { name: "Changes" }).click();
  const changes = page.getByTestId("changes");
  await expect(changes).toContainText("3 changed files vs origin/main");
  await changes.getByRole("button", { name: /docs\/events\.md/ }).click();
  await expect(changes.locator(".file-head")).toContainText("docs/events.md");

  // Cancel needs a confirmation; relaunch brings it back.
  await page.getByTestId("cancel").click();
  await page.getByTestId("confirm-cancel").click();
  await expect(page.getByTestId("task-state")).toHaveText("Cancelled");
  await expect(page.locator(".state-note")).toContainText("Cancelled from the app");
  await page.getByTestId("relaunch").click();
  await expect(page.getByTestId("task-state")).toHaveText("Running");
  await expect.poll(termText).toContain("relaunched on");
});

test("worker view: input into a gone terminal says so and leaves Take over", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await expect(page).toHaveURL(/#\/t\//);
  const term = page.getByTestId("terminal");
  // Wait for the terminal to open: the Take over button shows only when live.
  // (The screen's contents vary with what earlier tests did to this task.)
  await expect(term.getByTestId("term-takeover")).toBeVisible();

  // The worker has exited: quarkd drops its route, so input answers 404.
  let inputs = 0;
  await page.route("**/v1/terminals/*/input", async (route) => {
    inputs++;
    await route.fulfill({ status: 404, contentType: "application/json", body: JSON.stringify({ error: { code: "not_found", message: "resource not found" } }) });
  });
  await term.locator(".xterm").click();
  await term.getByTestId("term-takeover").click();
  await expect(term.getByTestId("term-typing-note")).toBeVisible();
  await page.keyboard.type("x");
  await expect(term).toContainText("This terminal has ended, so your keys did not reach the agent.");
  await expect(term.getByRole("button", { name: "Retry" })).toBeVisible();
  // Take over is left: the typing note and highlight go, and further keys send nothing.
  await expect(term.getByTestId("term-typing-note")).toHaveCount(0);
  await expect(term).not.toHaveClass(/term-typing/);
  await page.keyboard.type("abc");
  expect(inputs).toBe(1);
});

test("worker view: its message box answers screen prompts and stops the worker; Ctrl+K asks the coordinator beside it", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Terminal sessions" }).click();
  await expect(page).toHaveURL(/#\/t\//);
  const box = page.getByTestId("worker-composer");
  const termText = terminalText(page);
  // The worker's box under its terminal; the coordinator's own box beside it, no dock.
  await expect(page.getByTestId("dock")).toHaveCount(0);
  await expect(box.getByRole("textbox", { name: "Message the worker" })).toBeVisible();

  // A permission prompt on the worker's screen shows as buttons; a message waits for it.
  const tid = decodeURIComponent(page.url().split("#/t/")[1]);
  await page.evaluate(async (id) => { await fetch(`http://127.0.0.1:7392/mock/tasks/${encodeURIComponent(id)}/screen-prompt`, { method: "POST" }); }, tid);
  const prompt = box.getByTestId("screen-prompt");
  await expect(prompt).toContainText("The worker is asking Do you want to proceed?");
  await expect(prompt.getByRole("button")).toHaveText(["Yes", "Yes, and don't ask again for npm test", "No, and tell Claude what to do differently (esc)"]);
  await expect(box.getByLabel("Message the worker")).toHaveAttribute("placeholder", /waits until the prompt above is answered/);
  await prompt.getByRole("button", { name: "Yes", exact: true }).click();
  await expect(prompt).toHaveCount(0);
  await expect.poll(termText).toContain("[chose 1]");

  // Stop, with the box empty, interrupts the worker.
  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(":interrupt") && r.url().includes("/v1/tasks/"));
  await box.getByTestId("composer-stop").click();
  await asked;
  await expect.poll(termText).toContain("[interrupted by user]");

  // Ctrl+K goes to the coordinator's box beside it, about this worker.
  await page.keyboard.press("Control+k");
  const ask = page.getByTestId("coordinator-chat").getByRole("textbox", { name: "Message the coordinator" });
  await expect(ask).toBeFocused();
  await expect(ask).toHaveAttribute("placeholder", "Ask the coordinator about this worker");
  // (Sending to the coordinator from here is covered by the dock test in shell.spec.ts.)
});

test("worker view: why this agent, live on relaunch and kept after the task ends", async ({ page }) => {
  // No classifier configured: the coordinator picked.
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Terminal sessions" }).click();
  await page.getByRole("tab", { name: "Why this agent" }).click();
  const why = page.getByTestId("why-this-agent");
  await expect(why.getByTestId("why-summary").first()).toHaveText("No classifier is configured (provider: none), so the coordinator picked codex.");
  await expect(why.getByTestId("why-classifier").first()).toHaveText("none (the coordinator picked)");
  await expect(why.getByTestId("why-agent").first()).toContainText("account Default");

  // A relaunch is recorded and streams in; the first spawn stays listed below it.
  await page.getByTestId("relaunch").click();
  await expect(why.locator("section.why-record")).toContainText("Relaunch");
  await expect(why.locator("section.why-record").getByTestId("why-summary")).toContainText("dispatch rules were not consulted again");
  await expect(why.locator("details.why-record")).toHaveCount(1);
  await why.locator("details.why-record summary").click();
  await expect(why.locator("details.why-record").getByTestId("why-summary")).toContainText("the coordinator picked codex");

  // The classifier matched a rule: every candidate with its pass or fail reason.
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await page.getByRole("tab", { name: "Why this agent" }).click();
  await expect(why).toContainText("The classifier matched rule rule_1 (A focused change inside one crate with tests.) at 0.91 confidence.");
  await expect(why).toContainText("system1 · jev-1.13.0 · 91% confidence");
  const cands = why.getByTestId("why-candidate");
  await expect(cands).toHaveCount(3);
  await expect(why.getByTestId("why-candidates").first()).toContainText("2 of 3 passed");
  await expect(cands.filter({ hasText: "cursor:cursor-grok-4.6-medium" }).first()).toContainText("profile floor all_models below 15%");
  await expect(cands.filter({ hasText: "claude-code:claude-sonnet-5" }).first()).toContainText("chosen");

  // A finished task keeps its record.
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Daemon skeleton" }).click();
  await page.getByRole("tab", { name: "Why this agent" }).click();
  await expect(why.getByTestId("why-summary")).toContainText("the coordinator picked claude-code");
});

test("the Brief tab shows the issue a worker was started for and the brief it received", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await page.getByRole("tab", { name: "Brief" }).click();
  const brief = page.getByTestId("worker-brief");
  const issue = brief.getByTestId("brief-issue");
  await expect(issue).toContainText("qk-30");
  await expect(issue).toContainText("Event stream resyncs slow clients from the store");
  await expect(issue).toContainText("bug · P1");
  await expect(issue.getByRole("link", { name: "#47" })).toHaveAttribute("href", "https://github.com/quark-systems/quark/issues/47");
  await expect(brief.getByTestId("brief-intent")).toContainText("When a client lags, resync it from the store");
  await expect(brief.getByTestId("brief-spec").locator("li")).toHaveCount(4);
  await expect(brief.getByTestId("brief-spec").locator("code").first()).toHaveText("resync");
  await expect(brief.getByTestId("brief-dispatch")).toContainText("by the coordinator");
  await expect(brief.getByTestId("brief-dispatch")).toContainText("Checked by the verification gate before its PR opens");
  await expect(brief.getByTestId("brief-dispatch")).toContainText("Asks you before merging");
  await brief.getByTestId("brief-launch").locator("summary").click();
  await expect(brief.getByTestId("brief-launch")).toContainText("Current worker role contract");
  // The issue opens in the project's Issues tab.
  await issue.getByRole("link", { name: "qk-30" }).click();
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-30$/);

  // A finished worker without an issue or a brief says so.
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Daemon skeleton" }).click();
  await page.getByRole("tab", { name: "Brief" }).click();
  await expect(brief.getByTestId("brief-no-issue")).toHaveText("No issue: this worker was not started for one.");
  await expect(brief.getByTestId("brief-none")).toHaveText("No brief recorded for this worker.");
  await expect(brief.getByTestId("brief-dispatch")).toContainText("by the coordinator");
});

test("a queued task explains that it has no terminal or changes yet", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Harness registry trait" }).click();
  await expect(page.getByTestId("no-terminal")).toHaveText("No terminal yet: this task has no worker running.");
  await expect(page.getByTestId("terminal").getByRole("button", { name: "Retry" })).toHaveCount(0);
  await page.getByRole("tab", { name: "Changes" }).click();
  await expect(page.getByTestId("changes")).toContainText("This task has no working copy yet.");
});

test("command palette jumps to a task", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("project-card").first()).toBeVisible();
  await page.keyboard.press("Control+p");
  // "task" narrows to tasks: the draft PR of the same name is listed too.
  await page.getByPlaceholder("Jump to a project, task, decision or pull request…").fill("task pricing page");
  await page.keyboard.press("Enter");
  await expect(page.locator(".header h1")).toHaveText("Pricing page on the new grid");
});

test("decisions inbox: the project decision log across every project, answered from the keyboard", async ({ page }) => {
  await open(page, "#/");
  await expect(page.getByTestId("inbox-count")).toHaveText("2");

  // The palette jumps straight to a decision.
  await page.keyboard.press("Control+p");
  await page.getByPlaceholder("Jump to a project, task, decision or pull request…").fill("answer history");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/#\/inbox\/d-1$/);
  const detail = page.getByTestId("decision-detail");
  await expect(detail).toContainText("Keep the full answer history per decision");
  await expect(page.getByTestId("decision-evidence")).toBeVisible();

  // Open decisions from every project, each row tagged with its project; j/k move the selection.
  const rows = page.getByTestId("decision-log-row");
  await expect(rows).toHaveCount(2);
  await expect(rows.filter({ hasText: "Launch the new design" })).toContainText("Website refresh");
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/#\/inbox\/d-2$/);
  await page.keyboard.press("k");
  await expect(page).toHaveURL(/#\/inbox\/d-1$/);
  await expect(detail).toContainText("Keep the full answer history per decision");

  // r focuses the answer box; Ctrl+Enter sends the picked option.
  await page.keyboard.press("r");
  await expect(detail.getByLabel("Why (optional, goes in the log)")).toBeFocused();
  await detail.getByRole("radio", { name: /Only the latest answer/ }).check();
  await detail.getByLabel("Why (optional, goes in the log)").press("Control+Enter");
  await expect(page.getByTestId("decision-answer")).toContainText("Only the latest answer");
  await page.getByTestId("decisions-filter-open").click();
  await expect(rows).toHaveCount(1);
});

test("PR center: the review loop's rounds, newest first with its steps", async ({ page }) => {
  await open(page, "#/pr/pr-1");
  const rounds = page.getByTestId("pr-rounds").getByTestId("pr-round");
  await expect(rounds).toHaveCount(2);
  await expect(rounds.first()).toContainText("Round 2 passed");
  await expect(rounds.first()).toContainText("Repository checks passed");
  await expect(rounds.nth(1)).toContainText("Round 1 failed");
  await expect(rounds.nth(1).getByRole("link", { name: "Report" })).toHaveAttribute("href", /issuecomment-1$/);
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/pr-rounds.png` });
  // The round links to its reviewer, which is on no list of workers.
  const review = rounds.first().getByTestId("round-review");
  await expect(review).toContainText("scripts/openapi-check.sh:12");
  const use = rounds.first().getByTestId("round-verification");
  await expect(use).toContainText("Not tried ci-annotation: Needs a GitHub Actions run.");
  await expect(use.getByRole("link", { name: /claude/ })).toHaveAttribute("href", "#/t/t-verifier");
  await expect(page.getByText("Review PR #2 (round 2)")).toHaveCount(0);
  await review.getByRole("link", { name: /codex/ }).click();
  await expect(page).toHaveURL(/#\/t\/t-reviewer/);
  await expect(page.getByText("Review PR #2 (round 2)").first()).toBeVisible();
  // A PR the loop never judged has no such panel.
  await open(page, "#/pr/pr-2");
  await expect(page.getByTestId("pr-evidence")).toBeVisible();
  await expect(page.getByTestId("pr-rounds")).toHaveCount(0);
});

test("PR center: list by state, checks, line comment, merge, standing approval", async ({ page }) => {
  await open(page, "#/");
  await page.getByTestId("nav-prs").click();
  await expect(page).toHaveURL(/#\/prs$/);
  const list = page.getByTestId("pr-list");
  await expect(list.getByTestId("pr-row")).toHaveCount(3);
  await expect(list).toContainText("Checks failing");
  await expect(list).toContainText("A check was cancelled");
  await page.getByTestId("prs-tab-draft").click();
  await expect(list.getByTestId("pr-row")).toHaveText(/Pricing page on the new grid/);
  await page.getByTestId("prs-tab-open").click();

  // Keyboard: the newest open PR is selected first; j moves to the next, Enter opens it.
  await page.keyboard.press("j");
  await page.keyboard.press("Enter");
  await expect(page.locator(".header h1")).toHaveText("OpenAPI check in CI");
  await expect(page.getByTestId("pr-checks")).toContainText("CI / desktop-app");
  await expect(page.getByTestId("pr-evidence")).toContainText("Playwright journeys");

  // The PR opens on its description; a line comment goes to the worker with its path, line and side.
  await expect(page.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
  await page.getByRole("tab", { name: "Diff" }).click();
  await page.getByTestId("pr-diff").getByTestId("diff-file").filter({ hasText: "quarkd/src/events.rs" }).locator("tr.commentable td.ln").nth(1).click();
  await page.getByLabel("Line comment").fill("Name this constant");
  await page.getByTestId("pr-diff").getByRole("button", { name: "Comment", exact: true }).click();
  await expect(page.getByTestId("line-comment")).toHaveText("Name this constant");
  const sent = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/mock/pr-comments")).json());
  expect(sent).toEqual([expect.objectContaining({ pull_request_id: "pr-1", text: "Name this constant", side: "new" })]);
  expect(typeof sent[0].line).toBe("number");
  expect(sent[0].path).toBeTruthy();

  // Files collapse and expand together; a collapsed file keeps its header and counts.
  const prDiff = page.getByTestId("pr-diff");
  await prDiff.getByRole("button", { name: "Collapse all files" }).click();
  await expect(prDiff.locator("table.diff")).toHaveCount(0);
  await expect(prDiff.getByTestId("diff-file").first().locator(".dv-counts")).toBeVisible();
  await prDiff.getByRole("button", { name: "Expand all files" }).click();
  await expect(prDiff.locator("table.diff").first()).toBeVisible();

  // A refused merge says why in full, even in a narrow window; merging again goes through.
  await page.evaluate(() => fetch("http://127.0.0.1:7392/mock/pull-requests/pr-1/behind", { method: "POST" }));
  await page.setViewportSize({ width: 900, height: 900 });
  // Leaving the PR while it merges loses neither the merge nor its result.
  await page.getByTestId("merge").click();
  await expect(page.getByTestId("merge")).toHaveText("Merging…");
  await page.locator(".header a.crumb").click();
  await expect(page).toHaveURL(/#\/prs$/);
  await page.goBack();
  const result = page.getByTestId("merge-result");
  await expect(result).toHaveText("Not merged: 9f1e2d3c4b did not contain main's tip, so it was rebased and pushed as 4c3b2a1f9e; the gates passed on it, so merge again once its checks pass (409)");
  await expect(result).toBeInViewport({ ratio: 1 });
  expect(await result.evaluate((el) => el.scrollHeight <= el.clientHeight && el.scrollWidth <= el.clientWidth)).toBe(true);
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.getByTestId("merge").click();
  await expect(page.getByTestId("pr-state")).toHaveText("Merged");
  await expect(result).toHaveCount(0);

  // A PR with failing checks cannot be merged; the reason is shown.
  await page.goto("/?daemon=http://127.0.0.1:7392#/pr/pr-2");
  await expect(page.getByTestId("merge-blocker")).toHaveText("Checks are failing.");
  await expect(page.getByTestId("merge")).toBeDisabled();
  await expect(page.getByTestId("pr-reviews")).toContainText("mattsanchez requested changes");

  // Standing approval toggles per Project and sticks on the daemon.
  await page.getByTestId("standing-approval").click();
  await expect(page.getByTestId("standing-approval")).toHaveClass(/on/);
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark")).json());
  expect(proj.standing_approval).toBe(true);
});

test("a PR that does not exist says so, and leaves Quark in two clicks", async ({ page }) => {
  await open(page, "#/prs");
  await page.evaluate(() => fetch("http://127.0.0.1:7392/mock/pull-requests/stray", { method: "POST" }));
  await page.getByTestId("prs-tab-closed").click();
  const row = page.getByTestId("pr-row").filter({ hasText: "quark-systems/quark#226" });
  await expect(row).toContainText("not found");
  await row.click();
  await expect(page.getByTestId("pr-missing")).toContainText("quark-systems/quark has no pull request #226");
  await page.getByTestId("remove-pr").click();
  await page.getByTestId("confirm-remove").click();
  await expect(page).toHaveURL(/#\/prs$/);
  await page.getByTestId("prs-tab-closed").click();
  await expect(row).toHaveCount(0);
  await page.reload();
  await page.getByTestId("prs-tab-closed").click();
  await expect(row).toHaveCount(0);
});

test("PR view opens on the rendered description, then comments, reviews and inline threads", async ({ page }) => {
  await open(page, "#/pr/pr-2");
  await expect(page.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
  const body = page.getByTestId("pr-body");
  await expect(body.getByRole("heading", { name: "What changed" })).toBeVisible();
  await expect(body.locator("strong")).toHaveText("control mode");
  await expect(body.locator("pre code")).toContainText("cargo test -p quarkd workers::tmux");

  const conv = page.getByTestId("pr-conversation");
  const comment = conv.getByTestId("pr-comment").first();
  await expect(comment).toContainText("quark-bot");
  await expect(comment.locator("code")).toHaveText("9f1e2d3");
  const review = conv.getByTestId("pr-review");
  await expect(review).toHaveCount(1);
  await expect(review).toContainText("mattsanchez requested changes");
  await expect(review).toContainText("Resize should debounce; the pane flickers.");
  // The bot's reply sits in the thread it answers, not as a review of its own.
  const thread = review.getByTestId("pr-thread");
  await expect(thread.locator(".pr-thread-comment")).toHaveCount(2);
  await expect(thread.locator(".pr-thread-comment").nth(1)).toContainText("raise it to 40");

  // The thread's file and line open the diff at that line.
  await thread.getByTestId("pr-thread-link").click();
  await expect(page.getByRole("tab", { name: "Diff" })).toHaveAttribute("aria-selected", "true");
  const line = page.getByTestId("diff-focused-line");
  await expect(line).toBeVisible();
  await expect(line).toContainText("pub const MIN_COLS: u16 = 20;");

  // A comment made on the forge streams in.
  await page.getByRole("tab", { name: "Overview" }).click();
  await page.evaluate(() => fetch("http://127.0.0.1:7392/mock/pull-requests/pr-2/forge-comments", {
    method: "POST", body: JSON.stringify({ author: "reviewer", body: "Debounced in the **next** push, thanks." }),
  }));
  await expect(conv.getByTestId("pr-comment").filter({ hasText: "Debounced in the next push" })).toBeVisible();
  await expect(conv.getByTestId("pr-comment").last().locator("strong")).toHaveText("next");

  // A PR without a description says so.
  await open(page, "#/pr/pr-3");
  await expect(page.getByTestId("pr-no-body")).toHaveText("No description.");
  await expect(page.getByTestId("pr-no-comments")).toHaveText("No comments or reviews yet.");
});

test("the PR's GitHub links open in the default browser through the desktop shell", async ({ page }) => {
  // Stand in for the desktop shell's opener; the app hands it the PR's address.
  await page.addInitScript(() => {
    (window as any).__opened = [];
    (window as any).__quarkOpenUrl = async (u: string) => { (window as any).__opened.push(u); };
  });
  const opened = () => page.evaluate(() => (window as any).__opened);
  await open(page, "#/pr/pr-2");
  await page.getByTestId("pr-forge-link").click();
  await expect.poll(opened).toEqual(["https://github.com/quark-systems/quark/pull/15"]);
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "OpenAPI check in CI" }).click();
  await page.getByTestId("worker-pr-link").click();
  await expect.poll(async () => (await opened()).at(-1)).toBe("https://github.com/quark-systems/quark/pull/2");
  expect(page.context().pages()).toHaveLength(1);
});

test("PR diff shows images: before and after for a changed one, and an added SVG as a picture", async ({ page }) => {
  await open(page, "#/pr/pr-1");
  await page.getByRole("tab", { name: "Diff" }).click();
  const diff = page.getByTestId("pr-diff");

  // A changed PNG: before and after, side by side, each loaded as an image.
  const icon = diff.getByTestId("diff-file").filter({ hasText: "32x32.png" });
  await expect(icon.getByText("Binary file not shown.")).toHaveCount(0);
  for (const side of ["base", "head"]) {
    const img = icon.getByTestId(`image-${side}`).locator("img");
    await expect(img).toBeVisible();
    await expect.poll(() => img.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBe(side === "base" ? 32 : 64);
  }
  await expect(icon.getByTestId("image-base")).toContainText("Before");
  await expect(icon.getByTestId("image-head")).toContainText("64 × 64");

  // An added SVG shows as a picture; its script never runs, and its markup is one click away.
  const svg = diff.getByTestId("diff-file").filter({ hasText: "flow.svg" });
  await expect(svg.getByTestId("image-base")).toHaveCount(0);
  await expect(svg.getByTestId("image-head")).toContainText("Added");
  await expect.poll(() => svg.getByTestId("image-head").locator("img").evaluate((el: HTMLImageElement) => el.naturalWidth)).toBe(240);
  expect(await page.title()).not.toBe("pwned");
  await expect(svg.locator("table.diff")).toHaveCount(0);
  await svg.getByTestId("svg-source").click();
  await expect(svg.locator("table.diff")).toContainText("<rect x=\"10\"");

  // The daemon serves the SVG as an image, never as a page.
  const res = await page.evaluate(() => fetch("http://127.0.0.1:7392/v1/pull-requests/pr-1/files?path=docs/flow.svg&side=head").then((r) => r.headers.get("content-type")));
  expect(res).toBe("image/svg+xml");
});

test("PR diff has a changed-files tree: marks, joined folders, jump, scroll sync, filters and viewed", async ({ page }) => {
  await open(page, "#/pr/pr-1");
  await page.evaluate(() => localStorage.clear());
  await page.getByRole("tab", { name: "Diff" }).click();
  const tree = page.getByTestId("file-tree");
  const rows = tree.getByTestId("file-tree-file");

  // Only the changed files, each with its change; a folder with one folder in it is one row.
  await expect(rows).toHaveCount(8);
  await expect(rows.filter({ hasText: "openapi.old.json" })).toHaveAttribute("data-status", "deleted");
  await expect(rows.filter({ hasText: "check-openapi.sh" })).toHaveAttribute("data-status", "renamed");
  await expect(rows.filter({ hasText: "schema_check.rs" })).toHaveAttribute("data-status", "added");
  await expect(rows.filter({ hasText: "events.rs" })).toHaveAttribute("data-status", "modified");
  await expect(tree.getByRole("treeitem", { name: "ui/src/hooks" })).toBeVisible();
  // The diff reads in the tree's order: folders first.
  await expect(page.getByTestId("diff-file").first()).toContainText("api/openapi.old.json");
  await expect(rows.first()).toHaveAttribute("aria-selected", "true");

  // Picking a file scrolls the diff to it and marks it; scrolling back marks the file in view.
  await rows.filter({ hasText: "useEvents.ts" }).click();
  const target = page.getByTestId("diff-file").filter({ hasText: "ui/src/hooks/useEvents.ts" });
  await expect(target.locator(".file-head")).toBeInViewport();
  await expect(rows.filter({ hasText: "useEvents.ts" })).toHaveAttribute("aria-selected", "true");
  await page.getByTestId("pr-diff-scroll").evaluate((el) => el.scrollTo({ top: 0 }));
  await page.getByTestId("pr-diff-scroll").dispatchEvent("wheel");
  await expect(rows.first()).toHaveAttribute("aria-selected", "true");

  // Folders fold, by click and by keyboard.
  await tree.getByRole("treeitem", { name: "crates/quarkd" }).click();
  await expect(rows).toHaveCount(6);
  await page.keyboard.press("ArrowRight");
  await expect(rows).toHaveCount(8);

  // The filter box narrows the tree only, opening every folder that holds a match.
  await page.getByTestId("file-tree-filter").fill("openapi");
  await expect(rows).toHaveCount(3);
  await expect(tree.getByRole("treeitem", { name: "crates/quarkd/tests/openapi" })).toBeVisible();
  await expect(page.getByTestId("diff-file")).toHaveCount(8);
  await page.getByTestId("file-tree-filter").fill("");

  // Viewed collapses a file, is counted, and can hide viewed files from the tree and the diff.
  const first = page.getByTestId("diff-file").first();
  await first.getByTestId("file-viewed").check();
  await expect(first.locator("table.diff")).toHaveCount(0);
  await expect(page.getByTestId("viewed-count")).toHaveText("1 / 8 viewed");
  await page.getByTestId("file-filter-menu").click();
  await page.getByTestId("filter-viewed").click();
  await page.keyboard.press("Escape");
  await expect(rows).toHaveCount(7);
  await expect(page.getByTestId("diff-file")).toHaveCount(7);

  // A file type can be hidden from both.
  await page.getByTestId("file-filter-menu").click();
  await page.getByRole("menuitemcheckbox", { name: /\.rs/ }).click();
  await page.keyboard.press("Escape");
  await expect(rows).toHaveCount(5);
  await expect(page.getByTestId("diff-file").filter({ hasText: "events.rs" })).toHaveCount(0);

  // The tree hides and stays hidden.
  await page.getByTestId("file-tree-toggle").click();
  await expect(tree).toHaveCount(0);
  await page.reload();
  await page.getByRole("tab", { name: "Diff" }).click();
  await expect(page.getByTestId("diff-file").first()).toBeVisible();
  await expect(page.getByTestId("file-tree")).toHaveCount(0);
  // Viewed marks survive a reload.
  await expect(page.getByTestId("viewed-count")).toHaveText("1 / 8 viewed");
});

test("PR diff marks the files that conflict with the base branch", async ({ page }) => {
  await open(page, "#/pr/pr-3");
  await page.getByRole("tab", { name: "Diff" }).click();
  await expect(page.getByTestId("pr-conflicts")).toHaveText("Conflicts with main in 1 file, marked in the file tree.");
  const rows = page.getByTestId("file-tree").getByTestId("file-tree-file");
  await expect(rows.filter({ hasText: "plans.ts" })).toHaveAttribute("data-status", "conflicted");
  await expect(rows.filter({ hasText: "pricing.tsx" })).toHaveAttribute("data-status", "modified");
  await expect(page.getByTestId("diff-file").filter({ hasText: "src/lib/plans.ts" }).locator(".dv-flag.conflict")).toHaveText("Conflict");
});

test("PR diff: a preview opened before the other version has loaded keeps its image", async ({ page }) => {
  // An image already in memory can load as soon as it is in the page, before React's effects run.
  // The first img arrives inside the dialog subtree, so no listener is added and its real load measures it.
  // React then replaces the img directly, and the capture listener swallows that load — so the size shown
  // must be the one kept with the image. An effect that clears the size on a switch would leave it blank.
  await page.addInitScript(() => {
    const sel = "[data-testid=image-preview-viewport] img";
    new MutationObserver((changes) => {
      for (const n of changes.flatMap((c) => [...c.addedNodes])) {
        if (!(n instanceof HTMLImageElement) || !n.matches(sel)) continue;
        n.addEventListener("load", (e) => e.stopImmediatePropagation(), { capture: true });
      }
    }).observe(document, { childList: true, subtree: true });
  });
  let arrive = () => {};
  const held = new Promise<void>((done) => { arrive = done; });
  await page.route((u) => u.href.includes("32x32.png") && u.href.includes("base"), async (r) => { await held; await r.continue(); });
  await open(page, "#/pr/pr-1");
  await page.getByRole("tab", { name: "Diff" }).click();
  const icon = page.getByTestId("pr-diff").getByTestId("diff-file").filter({ hasText: "32x32.png" });
  await icon.getByRole("button", { name: /Preview .*after/ }).click();
  const preview = page.getByRole("dialog");
  await expect(preview).toContainText("64 × 64");
  arrive();
  await expect(preview.getByRole("button", { name: "After" })).toHaveAttribute("aria-pressed", "true");
  await page.evaluate(() => new Promise((done) => setTimeout(done, 200))); // the switch to it is over
  await expect(preview).toContainText("64 × 64");
  await expect(preview.getByTestId("image-preview-viewport").locator("img")).toBeVisible();
});

test("PR diff: clicking an image opens a full-screen preview that zooms, pans and flips between before and after", async ({ page }) => {
  await open(page, "#/pr/pr-1");
  await page.getByRole("tab", { name: "Diff" }).click();
  const icon = page.getByTestId("pr-diff").getByTestId("diff-file").filter({ hasText: "32x32.png" });
  await expect(icon.getByTestId("image-head").locator("img")).toBeVisible();
  await icon.getByRole("button", { name: /Preview .*after/ }).click();

  const preview = page.getByRole("dialog");
  await expect(preview).toBeVisible();
  await expect(preview).toContainText("After");
  await expect(preview).toContainText("64 × 64");
  const zoom = preview.getByTestId("image-preview-zoom");
  const img = preview.getByTestId("image-preview-viewport").locator("img");
  // Opens fitted to the window, so a 64px icon is shown far larger than 100%.
  const fitted = Number((await zoom.textContent())!.replace("%", ""));
  expect(fitted).toBeGreaterThan(400);
  await expect(preview.getByRole("button", { name: "Fit" })).toHaveAttribute("aria-pressed", "true");

  await preview.getByRole("button", { name: "100%" }).click();
  await expect(zoom).toHaveText("100%");
  await expect.poll(() => img.evaluate((el) => el.getBoundingClientRect().width)).toBe(64);
  await preview.getByRole("button", { name: "Zoom in" }).click();
  await expect(zoom).toHaveText("125%");
  await page.keyboard.press("-");
  await expect(zoom).toHaveText("100%");

  // The wheel zooms about the cursor; the page behind does not scroll.
  const box = (await preview.getByTestId("image-preview-viewport").boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, -200);
  await expect.poll(async () => Number((await zoom.textContent())!.replace("%", ""))).toBeGreaterThan(100);

  // Dragging pans the image.
  const before = (await img.boundingBox())!;
  await page.mouse.down();
  await page.mouse.move(box.x + box.width / 2 + 80, box.y + box.height / 2 + 40, { steps: 4 });
  await page.mouse.up();
  const after = (await img.boundingBox())!;
  expect(Math.round(after.x - before.x)).toBe(80);
  expect(Math.round(after.y - before.y)).toBe(40);

  // Left arrow flips to the before image; 0 fits it again.
  await page.keyboard.press("ArrowLeft");
  await expect(preview).toContainText("32 × 32");
  await expect(preview.getByRole("button", { name: "Before" })).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("0");
  await expect(preview.getByRole("button", { name: "Fit" })).toHaveAttribute("aria-pressed", "true");
  if (process.env.PREVIEW_SHOTS) await page.screenshot({ path: `${process.env.PREVIEW_SHOTS}/preview-before.png` });

  await page.keyboard.press("Escape");
  await expect(preview).toHaveCount(0);

  // An SVG opens too, and is redrawn at the zoomed size rather than stretched.
  const svg = page.getByTestId("pr-diff").getByTestId("diff-file").filter({ hasText: "flow.svg" });
  await svg.getByRole("button", { name: /Preview .*added/ }).click();
  await expect(page.getByRole("dialog")).toContainText("flow.svg");
  await page.getByRole("dialog").getByRole("button", { name: "100%" }).click();
  await page.keyboard.press("+");
  await expect.poll(() => page.getByRole("dialog").getByTestId("image-preview-viewport").locator("img").evaluate((el) => el.getBoundingClientRect().width)).toBe(300);
  if (process.env.PREVIEW_SHOTS) await page.screenshot({ path: `${process.env.PREVIEW_SHOTS}/preview-svg.png` });
  expect(await page.title()).not.toBe("pwned");
});

test("PR center: verification evidence with failing journeys, screenshots and traces", async ({ page }) => {
  await open(page, "#/pr/pr-2");
  const summary = page.getByTestId("pr-evidence");
  await expect(summary).toContainText("Playwright journeys");
  await expect(summary).toContainText("1 failed");
  await summary.getByRole("button", { name: /Playwright journeys/ }).click();

  const journeys = page.getByTestId("gate-journeys");
  await expect(journeys).toContainText("1 of 2 journeys passed");
  // The failing case comes first and opens with its message and artifacts.
  const failing = journeys.getByTestId("evidence-case").first();
  await expect(failing).toContainText("terminal resize keeps the prompt");
  await expect(failing.locator(".case-msg")).toContainText("Timeout: 30000ms");
  const trace = failing.getByRole("link", { name: "Open trace" });
  await expect(trace).toHaveAttribute("href", /^https:\/\/trace\.playwright\.dev\/\?trace=.*evidence%2Fartifacts%2Fpr-2-a3$/);
  const img = failing.locator(".shot img");
  await expect(img).toHaveJSProperty("complete", true);
  expect(await img.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBeGreaterThan(0);
  await failing.locator(".shot").click();
  await expect(page.getByTestId("lightbox")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("lightbox")).toBeHidden();

  // Passing cases stay collapsed; holdout cases are just names and results.
  await expect(journeys.getByTestId("evidence-case").nth(1).locator(".case-body")).toHaveCount(0);
  await expect(page.getByTestId("gate-holdout")).toContainText("pr-merge-refused");

  // The diff is still there behind its tab.
  await page.getByRole("tab", { name: "Diff" }).click();
  await expect(page.getByTestId("pr-diff")).toBeVisible();
});

test("accounts: Bob and Kiro show their logins, Bob takes an API key account, Kiro's default keeps a key", async ({ page }) => {
  await open(page, "#/accounts");
  const bob = page.getByTestId("accounts-bob");
  await expect(bob.getByTestId("account-row")).toHaveCount(1);
  await expect(bob.getByTestId("account-quota")).toContainText("71% left");
  const kiro = page.getByTestId("accounts-kiro");
  await expect(kiro.getByTestId("account-row")).toContainText("/home/demo/.kiro");
  await expect(kiro.getByTestId("account-quota")).toContainText("54% left");
  await expect(kiro.getByTestId("account-health")).toHaveText("Login unknown");

  // Kiro's default login keeps a key, so a quarkd launchd starts signs in too.
  await kiro.getByTestId("set-key").click();
  await kiro.getByLabel("API key for Default").fill("ksk_secret4321");
  await kiro.getByRole("button", { name: "Save" }).click();
  await expect(kiro.getByTestId("account-row")).toContainText("API key in your Keychain");
  await expect(kiro.getByTestId("account-health")).toHaveText("Logged in");
  await expect(page.locator("body")).not.toContainText("ksk_secret4321");
  await kiro.getByTestId("forget-key").click();
  await expect(kiro.getByTestId("account-health")).toHaveText("Login unknown");

  const form = page.getByTestId("add-account-form");
  await form.getByLabel("Harness").selectOption("bob");
  await expect(form.getByLabel("Config directory")).toHaveCount(0);
  await form.getByLabel("API key").fill("has space");
  await expect(form).toContainText("no spaces");
  await form.getByLabel("API key").fill("bob_ak_secret9876");
  await form.getByLabel("Team ID").fill("team-7");
  await form.getByRole("button", { name: "Add account" }).click();
  await expect(form.getByTestId("account-added")).toContainText("API key …9876");
  const key = bob.getByTestId("account-row").filter({ hasText: "API key …9876" });
  await expect(key).toContainText("API key in your Keychain, team team-7");
  await expect(key.getByTestId("account-quota")).toContainText("92% left");
  await expect(page.locator("body")).not.toContainText("bob_ak_secret9876");
});

test("accounts: add a second Claude account and see both with health and quota", async ({ page }) => {
  await open(page, "#/");
  await page.getByTestId("nav-accounts").click();
  await expect(page).toHaveURL(/#\/accounts$/);
  await expect(page.locator(".header h1")).toHaveText("Accounts");

  const claude = page.getByTestId("accounts-claude-code");
  await expect(claude.getByTestId("account-row")).toHaveCount(1);
  await expect(claude.getByTestId("account-row").first()).toContainText("Default");
  await expect(claude.getByTestId("account-health").first()).toHaveText("Logged in");
  await expect(claude.getByTestId("account-quota").first()).toContainText("62% left");
  await expect(page.getByTestId("accounts-codex").getByTestId("account-quota")).toContainText("88% left");

  // Adding: the form shows how to log in under the new directory and checks it.
  const form = page.getByTestId("add-account-form");
  await form.getByLabel("Harness").selectOption("claude-code");
  await form.getByLabel("Config directory").fill("relative/dir");
  await expect(form).toContainText("must be an absolute path");
  await expect(form.getByRole("button", { name: "Add account" })).toBeDisabled();
  await form.getByLabel("Label").fill("Work");
  await form.getByLabel("Config directory").fill("/home/demo/.claude-work");
  await expect(form).toContainText("CLAUDE_CONFIG_DIR=/home/demo/.claude-work claude");
  await form.getByLabel("Pools").fill("max");
  await form.getByRole("button", { name: "Add account" }).click();
  await expect(form.getByTestId("account-added")).toContainText("Added Work");

  // Both Claude accounts, each with health and quota; the new one's quota streams in.
  const rows = claude.getByTestId("account-row");
  await expect(rows).toHaveCount(2);
  const work = rows.filter({ hasText: "/home/demo/.claude-work" });
  await expect(work).toContainText("/home/demo/.claude-work");
  await expect(work.getByTestId("account-health")).toHaveText("Logged in");
  await expect(work.locator(".pill.accent")).toHaveText("max");
  await expect(work.getByTestId("account-quota")).toContainText("100% left");
  await expect(rows.first().getByTestId("account-quota")).toContainText("62% left");

  // Each account keeps its own token for worker hosts; only its last four characters show.
  const hostToken = work.locator(".kept-token");
  await hostToken.getByRole("button", { name: "Set host token" }).click();
  await hostToken.getByLabel("host token").fill("sk-ant-oat01-demo9876");
  await hostToken.getByRole("button", { name: "Save" }).click();
  await expect(hostToken).toContainText("Kept, ends in 9876");
  await expect(rows.first().locator(".kept-token")).toContainText("No host token");

  // The same directory again is refused with the daemon's message.
  await form.getByLabel("Config directory").fill("/home/demo/.claude-work");
  await form.getByRole("button", { name: "Add account" }).click();
  await expect(form.locator(".form-error")).toContainText("already an account");

  // Pools are edited in place; the default account can join one too.
  await rows.first().getByRole("button", { name: "Edit pools for Default" }).click();
  await rows.first().getByLabel("Pools for Default").fill("max");
  await rows.first().getByRole("button", { name: "Save" }).click();
  await expect(rows.first().locator(".pill.accent")).toHaveText("max");

  // A new Project's agent can name the pool.
  await page.getByTestId("nav-new-project").click();
  await page.getByText("Use another agent").click();
  await expect(page.getByLabel("Account pool")).toBeVisible();
  await page.getByRole("combobox", { name: "Account pool" }).click();
  await expect(page.getByRole("option")).toHaveText(["Default account", "Pool: max"]);
  await page.keyboard.press("Escape");

  // Disabling asks first, then the row says so; enabling is one flip.
  await page.getByTestId("nav-accounts").click();
  await work.getByRole("switch", { name: /Quark may use Work/ }).click();
  await expect(work.getByTestId("account-change")).toContainText("Disable Work?");
  await work.getByTestId("account-change-confirm").click();
  await expect(work.getByTestId("account-availability")).toHaveText("Disabled");
  await work.getByRole("switch", { name: "Enable Work for Quark" }).click();
  await expect(work.getByTestId("account-availability")).toHaveCount(0);

  // Removing shows what it touches first; the default account has no Remove button.
  await expect(rows.first().getByRole("button", { name: /^Remove/ })).toHaveCount(0);
  await work.getByRole("button", { name: "Remove Work" }).click();
  await expect(work.getByTestId("account-change")).toContainText("Remove Work?");
  await work.getByTestId("account-change-confirm").click();
  await expect(rows).toHaveCount(1);
});

test("memory: review proposals from the keyboard, browse entries with their commit, promote one", async ({ page }) => {
  await open(page, "#/p/quark");
  await expect(page.getByTestId("memory-count")).toHaveText("2");
  await page.getByTestId("nav-memory").click();
  await expect(page).toHaveURL(/#\/p\/quark\/memory$/);

  // Pending proposals are listed oldest first, each with links to its evidence.
  const rows = page.getByTestId("memory-row");
  const detail = page.getByTestId("memory-detail");
  await expect(rows).toHaveCount(2);
  await expect(rows.first()).toHaveAttribute("aria-current", "true");
  await expect(rows.first()).toContainText("Regenerate api/openapi.json");
  const evidence = detail.getByTestId("memory-evidence");
  await expect(evidence.getByRole("link", { name: "OpenAPI check in CI" })).toHaveAttribute("href", /^#\/t\//);
  await expect(evidence.getByRole("link", { name: "quark-systems/quark#2" })).toHaveAttribute("href", "#/p/quark/prs/pr-1");
  await expect(evidence).toContainText("crates/quarkd/tests/api.rs");

  // j/k move the selection.
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/#\/p\/quark\/memory\/mp-2$/);
  await expect(detail).toContainText("coordinator");
  await page.keyboard.press("k");
  await expect(page).toHaveURL(/#\/p\/quark\/memory\/mp-1$/);
  // The URL changes before the route re-renders; wait for mp-1's panel before pressing e.
  await expect(detail).toContainText("Regenerate api/openapi.json");

  // e focuses the entry text; Ctrl+Enter accepts it as edited and moves on to the next proposal.
  await page.keyboard.press("e");
  const box = page.getByLabel("Memory entry");
  await expect(box).toBeFocused();
  await expect(box).toHaveValue(/^Regenerate api\/openapi\.json/);
  await page.getByLabel("Reviewing as").fill("matt");
  await box.fill("Regenerate api/openapi.json whenever a route or shape changes.");
  await box.press("Control+Enter");
  await expect(page).toHaveURL(/#\/p\/quark\/memory\/mp-2$/);
  await expect(rows).toHaveCount(1);

  // x asks once more, then rejects.
  await page.keyboard.press("x");
  await expect(page.getByTestId("memory-reject")).toHaveText("Reject? Press x again");
  await page.keyboard.press("x");
  await expect(rows).toHaveCount(0);
  await expect(page.getByTestId("memory-list")).toContainText("Nothing to review");

  // With Beads, what this Project keeps is a Beads memory: the accepted learning is one, newest first.
  await page.keyboard.press("a");
  await expect(page.getByRole("button", { name: /^This project/ })).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(3);
  await expect(rows.first()).toContainText("Regenerate api/openapi.json whenever a route or shape changes.");
  await expect(rows.first()).toContainText("accepted by matt");
  await expect(detail).toContainText("Beads memory");
  await expect(detail.getByRole("link", { name: "OpenAPI check in CI" })).toBeVisible();
  await expect(page.getByTestId("memory-list")).toContainText("Accepted memory is a Beads record in the repo.");

  // Without Beads, a Project keeps files under memory/: each with the commit that added it.
  await open(page, "#/p/website/memory");
  await expect(page.getByRole("button", { name: /^To review/ })).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("a");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("The design tokens live in tokens.css");
  await expect(rows.first()).toContainText("accepted by matt");
  await expect(detail).toContainText("memory/");
  const commit = detail.getByTestId("memory-commit");
  await expect(commit).toHaveText(/^[0-9a-f]{10}$/);
  await page.keyboard.press("c");
  const view = page.getByTestId("memory-commit-view");
  await expect(view).toContainText("Remember: The design tokens live in tokens.css");
  await expect(view.getByTestId("diff-file")).toContainText("accepted_by: \"matt\"");
  await expect(view.getByTestId("diff-file")).toContainText("components never use raw hex.");

  // u promotes the entry to user-level memory.
  const shared = page.getByTestId("memory-shared");
  await expect(shared).toContainText("Only this Project's coordinator reads this entry.");
  await page.keyboard.press("u");
  await expect(shared).toContainText("Every Project's coordinator reads this entry.");
  await expect(shared).toContainText("promoted by matt");
  await expect(rows.first()).toContainText("user-level");

  // The daemon holds what the screen shows.
  const state = await page.evaluate(async () => {
    const get = async (path: string) => (await fetch("http://127.0.0.1:7392" + path)).json();
    return {
      shared: await get("/v1/memory"), proposals: await get("/v1/projects/quark/memory/proposals"),
      beads: await get("/v1/projects/quark/beads/memories"),
    };
  });
  expect(state.shared).toHaveLength(1);
  expect(state.shared[0]).toMatchObject({
    text: "The design tokens live in tokens.css; components never use raw hex.", project_id: "website", project_name: "Website refresh", promoted_by: "matt",
  });
  expect(state.proposals.map((m: any) => [m.id, m.state, m.decided_by])).toEqual([["mp-1", "accepted", "matt"], ["mp-2", "rejected", "matt"]]);
  expect(state.beads.find((m: any) => m.value.startsWith("Regenerate"))).toMatchObject({ accepted_by: "matt", source: "worker" });

  // Nothing is left to review on the board.
  await open(page, "#/p/quark");
  await expect(page.getByTestId("nav-memory")).toBeVisible();
  await expect(page.getByTestId("memory-count")).toHaveCount(0);
});

test("memory: the atlas, the river, a memory's lineage, the curator's proposals and the archive", async ({ page }) => {
  await page.request.post("http://127.0.0.1:7392/mock/projects/quark/memory/curated", { data: {
    note: "I read 7 memories. 2 changes need you.",
    memories: [
      { key: "stack-local", value: "Test stacks run on the laptop.", topic: "deploys", days: 12, reads: 1, strength: 0.4 },
      { key: "stack-aws", value: "Test stacks run on the AWS box, never on the laptop.", topic: "deploys", days: 3, reads: 5, strength: 0.8 },
      { key: "pr-open", value: "PR 12 is still open.", kind: "snapshot", topic: "deploys", days: 20, strength: 0.1 },
    ],
    items: [
      { action: "supersede", keys: ["stack-local"], keep: "stack-aws", why: "The newer one says where they run now." },
      { action: "expire", keys: ["pr-open"], why: "PR 12 merged." },
      { action: "charter", text: "Run the **gates** before a pull request.", why: "Every worker needs it." },
    ],
  } });
  // The mock daemon is shared, so other tests may have kept memories of their own.
  const count = async (path: string) => (await (await page.request.get(`http://127.0.0.1:7392/v1/projects/quark/${path}`)).json()).length as number;
  const kept = await count("beads/memories"), archived = await count("memory/archive");
  await open(page, "#/p/quark/memory");
  const detail = page.getByTestId("memory-detail");

  // The atlas: a dot for each memory, narrowed by a filter, opened by a click.
  await page.getByTestId("memory-view-atlas").click();
  const dots = page.getByTestId("atlas-dot");
  await expect(dots).toHaveCount(kept);
  await page.getByRole("button", { name: /^Faded/ }).click();
  await expect(page.getByTestId("memory-atlas")).toContainText("1 shown");
  await page.getByRole("button", { name: `All ${kept}` }).click();
  await page.getByRole("button", { name: /^e2e-serially-on-ci/ }).click();
  await expect(detail.getByTestId("memory-lineage")).toContainText("with two workers on CI");
  await expect(detail.getByTestId("memory-standing")).toContainText("68% strength");

  // A person corrects what Quark takes a memory to be.
  await detail.getByLabel("Topic").fill("tests");
  await detail.getByLabel("Topic").press("Enter");
  await expect(page.getByTestId("memory-atlas").getByTestId("atlas-topic").filter({ hasText: "tests" })).toBeVisible();

  await page.getByTestId("memory-view-river").click();
  await expect(page.getByTestId("memory-river")).toContainText(`${kept + archived} memories since`);

  // The curator: one accepted, one declined, the charter accepted and then edited.
  await page.getByTestId("memory-view-curator").click();
  await expect(page.getByTestId("memory-view-curator")).toHaveText("Curator 3");
  const curator = page.getByTestId("memory-curator");
  await expect(curator).toContainText("2 changes need you");
  await curator.getByTestId("curation-supersede").getByRole("button", { name: "Accept" }).click();
  await expect(curator.getByTestId("curation-supersede")).toHaveCount(0);
  await curator.getByTestId("curation-expire").getByRole("button", { name: "Decline" }).click();
  // The charter is revised by an agent, then by hand, before it is accepted.
  const proposed = curator.getByTestId("curation-charter");
  const ask = async (note: string) => {
    await proposed.getByRole("button", { name: "Ask for changes" }).click();
    await proposed.getByLabel("What to change").fill(note);
    await proposed.getByRole("button", { name: "Ask agent" }).click();
    await expect(proposed).toContainText("An agent is revising it");
    await expect(proposed.getByRole("button", { name: "Accept" })).toBeDisabled();
  };
  await ask("fail");
  await expect(proposed).toContainText("The agent changed nothing.");
  await ask("Name the port.");
  await expect(proposed.locator("p", { hasText: "Name the port." })).toBeVisible();
  await expect(proposed).not.toContainText("The agent changed nothing.");
  await proposed.getByRole("button", { name: "Edit" }).click();
  await proposed.getByLabel("Proposed charter").fill("Run the **gates** on port 4111.");
  await proposed.getByRole("button", { name: "Save", exact: true }).click();
  await expect(proposed).toContainText("Run the gates on port 4111.");
  await expect(page.getByTestId("memory-view-curator")).toHaveText("Curator 1");
  await proposed.getByRole("button", { name: "Edit" }).click();
  await proposed.getByLabel("Proposed charter").fill("Run the **gates** first.");
  await proposed.getByRole("button", { name: "Save and accept" }).click();
  await expect(proposed).toHaveCount(0);
  const charter = curator.getByTestId("memory-charter");
  await expect(charter).toContainText("Run the gates first.");
  await expect(charter.locator("strong")).toHaveText("gates");
  await charter.getByRole("button", { name: "Edit" }).click();
  await charter.getByLabel("Charter").fill("Run the gates twice.");
  await charter.getByRole("button", { name: "Save charter" }).click();
  await expect(charter).toContainText("Run the gates twice.");
  await expect(page.getByTestId("memory-view-curator")).toHaveText("Curator");

  // What was replaced is in the archive, and can be put back.
  await page.getByTestId("memory-view-list").click();
  await page.getByRole("button", { name: `Archive ${archived + 1}` }).click();
  await expect(detail).toContainText("Test stacks run on the laptop.");
  await expect(detail.getByRole("link", { name: "stack-aws" })).toBeVisible();
  await page.getByTestId("memory-restore").click();
  await expect(page.getByRole("button", { name: `Archive ${archived}` })).toBeVisible();
  await expect(page.getByRole("button", { name: `This project ${kept}` })).toBeVisible();

  // A proposal says which memories accepting it archives, with their text.
  const text = "Run the app's e2e suite with one worker on CI.";
  await page.request.post("http://127.0.0.1:7392/mock/projects/quark/memory/proposals", { data: { text, replaces: ["e2e-serially-on-ci"] } });
  await page.getByRole("button", { name: /^To review/ }).click();
  await page.getByTestId("memory-row").filter({ hasText: text }).click();
  await expect(detail.getByTestId("memory-replaces")).toContainText("the demo daemon is shared between tests");

  // Going back from the Atlas to something only the list has shows the list.
  await page.getByTestId("memory-view-atlas").click();
  await page.getByRole("button", { name: /^e2e-serially-on-ci/ }).click();
  await expect(detail.getByTestId("memory-lineage")).toBeVisible();
  await page.goBack();
  await expect(detail.getByTestId("memory-replaces")).toBeVisible();
  await page.getByTestId("memory-reject").click();
  await page.getByTestId("memory-reject").click();
  await expect(page.getByTestId("memory-row").filter({ hasText: text })).toHaveCount(0);
});

test("dispatch: edit rules, test them, save them as a commit and test again", async ({ page }) => {
  await open(page, "#/p/quark");
  await page.getByTestId("nav-settings").click();
  await page.getByTestId("settings-nav-dispatch").click();
  await expect(page).toHaveURL(/#\/p\/quark\/settings\/dispatch$/);

  // The rules on the Project repo: one rule with two ordered candidates, then the default. Each rule is
  // one row; its candidates are chips, and a chip opens its editor.
  const rows = page.getByTestId("dispatch-row");
  const detail = page.getByTestId("dispatch-detail");
  const save = page.getByTestId("dispatch-save");
  const editor = page.getByTestId("dispatch-candidate-editor");
  const chip = (row: number, i: number) => rows.nth(row).getByTestId("dispatch-candidate").nth(i);
  const typeModel = async (label: string, model: string) => {
    await editor.getByLabel(label, { exact: true }).click();
    await page.getByLabel(`${label}, other`).fill(model);
    await page.getByLabel(`${label}, other`).press("Enter");
    await expect(editor.getByLabel(label, { exact: true })).toHaveText(model);
    await expect(editor.getByLabel(label, { exact: true })).toBeFocused();
  };
  await expect(rows).toHaveCount(2);
  await expect(rows.first()).toHaveAttribute("aria-current", "true");
  await expect(rows.first()).toContainText("trivial-edit");
  await expect(rows.first().getByTestId("dispatch-candidate")).toHaveCount(2);
  await expect(rows.first().getByTestId("dispatch-select-ordered")).toHaveAttribute("data-state", "on");
  await expect(rows.first()).toContainText("as Default");
  await expect(rows.nth(1)).toContainText("Default");
  await expect(page.getByTestId("dispatch-classifier")).toContainText("No classifier is configured");
  await expect(detail.getByLabel("Rule name")).toHaveValue("trivial-edit");
  await expect(chip(0, 0)).toContainText("claude-sonnet-5");
  await expect(chip(0, 0)).toContainText("low");
  await expect(chip(0, 1)).toHaveAttribute("aria-label", /^Candidate 2: Pi · openai\/gpt-5\.5/);
  await expect(save).toBeDisabled();

  // t opens the test pane: a description, the rule it matches, and each candidate's pass or fail reason.
  await page.keyboard.press("t");
  const describe = page.getByLabel("Task description");
  await expect(describe).toBeFocused();
  await expect(page.getByTestId("dispatch-test-scope")).toHaveText("Tests the saved rules. Nothing is dispatched.");
  await describe.fill("Rename a field in the settings struct.");
  await describe.press("Control+Enter");
  const result = page.getByTestId("dispatch-test-result");
  const tested = result.getByTestId("dispatch-test-candidate");
  await expect(result.getByTestId("dispatch-test-rule")).toContainText("trivial-edit");
  await expect(result.getByTestId("dispatch-test-chosen")).toHaveText("claude-code:claude-sonnet-5 (low effort)");
  await expect(tested).toHaveCount(2);
  await expect(tested.first().getByTestId("dispatch-test-reason")).toHaveText("eligible");
  await expect(tested.first()).toContainText("Would be chosen");
  await expect(tested.first().getByTestId("dispatch-test-check")).toHaveText(
    [/Harness installed Claude Code 2\.1\.0/, /Model accepted model claude-sonnet-5, low effort/, /Account health Default: logged in/, /Quota headroom .*62% remaining/]);
  await expect(tested.nth(1).getByTestId("dispatch-test-reason")).toHaveText(/^Pi is not installed/);
  await expect(tested.nth(1).getByTestId("dispatch-test-check").first().getByLabel("failed")).toBeVisible();
  await expect(tested.nth(1).getByTestId("dispatch-test-check").nth(1).getByLabel("passed")).toBeVisible();

  // Back in the rules, each candidate is checked with its harness as it is edited.
  await describe.press("Escape");
  await page.keyboard.press("r");
  // A model is picked from the ones the harness takes, or typed under Other.
  await chip(0, 0).click();
  await expect(editor).toHaveAttribute("aria-label", "Candidate 1 in trivial-edit");
  await editor.getByLabel("Candidate 1 model", { exact: true }).click();
  await expect(page.getByRole("listbox", { name: "Candidate 1 model choices" }).getByRole("option"))
    .toHaveText([/Harness default/, /^opus/, /^sonnet/, /^haiku/, /^opusplan/, /^claude-sonnet-5/]);
  // Picking a model closes the list and keeps the editor open.
  await page.getByRole("listbox", { name: "Candidate 1 model choices" }).getByRole("option", { name: /^claude-sonnet-5/ }).click();
  await expect(page.getByRole("listbox")).toHaveCount(0);
  await expect(editor.getByLabel("Candidate 1 model", { exact: true })).toHaveText("claude-sonnet-5");
  await expect(editor.getByLabel("Candidate 1 model", { exact: true })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(editor).toHaveCount(0);
  await expect(chip(0, 0)).toBeFocused();
  await chip(0, 1).click();
  await expect(editor.getByRole("radio", { name: "Pi (not installed)" })).toHaveAttribute("data-state", "checked");
  await expect(editor.getByLabel("Candidate 2 model", { exact: true })).toHaveText("openai/gpt-5.5");
  await typeModel("Candidate 2 model", "gpt-5.5");
  await expect(editor.getByTestId("dispatch-issue")).toHaveText("Pi needs a provider/model id.");
  await expect(chip(0, 1).getByLabel("Has a problem")).toBeVisible();
  await expect(page.getByTestId("dispatch-dirty")).toBeVisible();
  await expect(save).toBeDisabled();
  await editor.getByRole("radio", { name: "Codex" }).click();
  // Codex's own catalog, read as each enabled account; one only the Work account can use says so.
  await editor.getByLabel("Candidate 2 model", { exact: true }).click();
  const codexModels = page.getByRole("listbox", { name: "Candidate 2 model choices" }).getByRole("option");
  await expect(codexModels.filter({ hasText: "gpt-6.2-sol" })).toContainText("default");
  await expect(codexModels.filter({ hasText: "gpt-6-luna" })).toContainText("Work");
  await codexModels.filter({ hasText: "gpt-6.2-sol" }).click();
  await expect(editor.getByLabel("Candidate 2 model", { exact: true })).toHaveText("gpt-6.2-sol");
  await typeModel("Candidate 2 model", "gpt-5.5");
  await editor.getByTestId("candidate-2-effort-low").click();
  await expect(editor.getByTestId("dispatch-issue")).toHaveCount(0);
  await expect(save).toBeEnabled();

  // n adds a rule, which cannot be saved until it says when it applies.
  await page.keyboard.press("Escape");
  await expect(chip(0, 1)).toBeFocused();
  await page.keyboard.press("n");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1)).toHaveAttribute("aria-current", "true");
  await expect(detail.getByLabel("Rule name")).toBeFocused();
  await expect(rows.nth(1)).toContainText("Fix");
  await expect(detail).toContainText("Say when the rule applies.");
  await expect(save).toBeDisabled();
  await detail.getByLabel("Rule name").fill("big-feature");
  await detail.getByLabel("When").fill("A feature that spans several crates.");
  await expect(chip(1, 0)).toHaveAttribute("aria-label", /^Candidate 1: Claude Code/);
  await chip(1, 0).click();
  await editor.getByTestId("candidate-1-effort-max").click();
  await expect(rows.nth(1)).not.toContainText("Fix");
  // A candidate's quota floor is edited with it, and shows on its chip.
  await editor.getByLabel("Candidate 1 quota floor").click();
  await expect(editor.getByLabel("Candidate 1 floor scope")).toHaveText("All models");
  await editor.getByLabel("Candidate 1 floor percent").fill("20");
  await expect(editor.getByLabel("Candidate 1 floor percent")).toHaveValue("20");
  await expect(chip(1, 0)).toContainText("20%");

  // K moves the rule ahead of the other; j reaches the default.
  await page.keyboard.press("Escape");
  await expect(chip(1, 0)).toBeFocused();
  await page.keyboard.press("Shift+K");
  await expect(rows.first()).toContainText("big-feature");
  await expect(rows.first()).toHaveAttribute("aria-current", "true");
  await page.keyboard.press("j");
  await page.keyboard.press("j");
  await expect(rows.nth(2)).toHaveAttribute("aria-current", "true");
  // In an ordered rule, a candidate moves earlier or later in the chain.
  await rows.nth(2).getByTestId("dispatch-add-candidate").click();
  await expect(editor).toHaveAttribute("aria-label", "Candidate 2 in Default");
  await editor.getByRole("radio", { name: "Codex" }).click();
  await editor.getByLabel("Move candidate 2 earlier").click();
  await expect(editor).toHaveAttribute("aria-label", "Candidate 1 in Default");
  await expect(chip(2, 0)).toHaveAttribute("aria-label", /^Candidate 1: Codex/);
  await page.keyboard.press("Escape");
  // By quota makes the candidates a pool: no order, and each shows the quota it has left.
  await expect(rows.nth(2).getByTestId("dispatch-default-select-ordered")).toHaveAttribute("data-state", "on");
  await rows.nth(2).getByTestId("dispatch-default-select-quota-balanced").click();
  await expect(rows.nth(2)).toContainText("Order doesn't matter");
  await expect(rows.nth(2).getByTestId("candidate-quota").first()).toBeVisible();
  await expect(rows.first()).toContainText("as Default");
  await chip(2, 1).click();
  await expect(editor.getByLabel("Move candidate 2 earlier")).toHaveCount(0);
  await page.keyboard.press("Escape");

  // The edited rules can be tested before they are saved; nothing reaches the Project repo.
  await page.keyboard.press("t");
  await expect(page.getByTestId("dispatch-test-scope")).toContainText("Tests the rules as edited here.");
  await describe.press("Control+Enter");
  await expect(result.getByTestId("dispatch-test-summary")).toContainText("These rules are not saved");
  await expect(result).toContainText("As edited, not saved");
  await expect(tested).toHaveCount(5);
  await expect(tested.first()).toContainText("claude-code (max effort)");
  await expect(tested.first()).toContainText("big-feature");
  await expect(tested.nth(2)).toContainText("codex:gpt-5.5 (low effort)");
  const before = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch")).json());
  expect(before.rules.map((r: any) => r.name)).toEqual(["trivial-edit"]);

  // Ctrl+Enter in the rules saves: one commit of dispatch.yaml on the Project repo.
  await describe.press("Escape");
  await page.keyboard.press("r");
  await page.keyboard.press("Control+Enter");
  await expect(page.getByTestId("dispatch-commit")).toHaveText(/^Saved as commit [0-9a-f]{10}$/);
  await expect(page.getByTestId("dispatch-dirty")).toHaveCount(0);
  await expect(save).toBeDisabled();
  const after = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch")).json());
  expect(after.revision).not.toBe(before.revision);
  expect(after.commit).not.toBe(before.commit);
  expect(after).toMatchObject({
    default_select: "quota-balanced",
    rules: [
      { name: "big-feature", when: "A feature that spans several crates.", candidates: [{ harness: "claude-code", model: null, effort: "max", pool: null }] },
      { name: "trivial-edit", candidates: [
        { harness: "claude-code", model: "claude-sonnet-5", effort: "low" }, { harness: "codex", model: "gpt-5.5", effort: "low" }] },
    ],
    default: [{ harness: "codex" }, { harness: "claude-code", effort: "high" }],
  });

  // The saved rules are what a test now matches against.
  await page.keyboard.press("t");
  await expect(page.getByTestId("dispatch-test-scope")).toContainText("Tests the saved rules.");
  await describe.fill("Build the feature flag service.");
  await describe.press("Control+Enter");
  await expect(result.getByTestId("dispatch-test-rule")).toContainText("big-feature");
  await expect(result.getByTestId("dispatch-test-chosen")).toHaveText("claude-code (max effort)");
  await expect(tested).toHaveCount(1);
  await expect(result).not.toContainText("As edited, not saved");

  // x asks once more, then deletes the rule; Revert brings back what is saved.
  await describe.press("Escape");
  await page.keyboard.press("r");
  await page.keyboard.press("k");
  await expect(rows.nth(1)).toHaveAttribute("aria-current", "true");
  await page.keyboard.press("x");
  await expect(page.getByTestId("dispatch-delete")).toHaveText("Delete? Press x again");
  await page.keyboard.press("x");
  await expect(rows).toHaveCount(2);
  await expect(page.getByTestId("dispatch-dirty")).toBeVisible();
  await page.getByRole("button", { name: "Revert" }).click();
  await expect(rows).toHaveCount(3);
  await expect(page.getByTestId("dispatch-dirty")).toHaveCount(0);

  // An OpenCode candidate takes an effort as its model variant: pick the
  // harness, a provider/model, and xhigh, then save and reload.
  await rows.first().getByTestId("dispatch-add-candidate").click();
  await expect(editor).toHaveAttribute("aria-label", "Candidate 2 in big-feature");
  await editor.getByRole("radio", { name: "OpenCode" }).click();
  await typeModel("Candidate 2 model", "genesis/glimmer");
  await editor.getByTestId("candidate-2-effort-xhigh").click();
  await expect(editor.getByTestId("dispatch-issue")).toHaveCount(0);
  await expect(chip(0, 1)).toContainText("genesis/glimmer");
  await expect(chip(0, 1)).toContainText("xhigh");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Control+Enter");
  await expect(page.getByTestId("dispatch-commit")).toHaveText(/^Saved as commit [0-9a-f]{10}$/);
  const saved = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch")).json());
  expect(saved.rules[0].candidates).toContainEqual({ harness: "opencode", model: "genesis/glimmer", effort: "xhigh", pool: null });
  await page.reload();
  await expect(page).toHaveURL(/#\/p\/quark\/settings\/dispatch$/);
  await expect(rows.first().getByTestId("dispatch-candidate")).toHaveCount(2);
  await expect(chip(0, 1)).toContainText("genesis/glimmer");
  await expect(chip(0, 1)).toContainText("xhigh");

  // A save that started from rules main no longer has is refused, and the screen offers the rules on main.
  const current = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch")).json());
  await page.evaluate(async (revision) => {
    await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch", {
      method: "PUT", headers: { "content-type": "application/json" },
      body: JSON.stringify({ revision, default_select: "ordered", rules: [], default: [{ harness: "codex" }] }),
    });
  }, current.revision);
  await page.keyboard.press("x");
  await page.keyboard.press("x");
  await page.keyboard.press("Control+Enter");
  await expect(page.getByTestId("dispatch-error")).toContainText("dispatch.yaml changed on main");
  await page.getByRole("button", { name: "Load the rules on main" }).click();
  await expect(rows).toHaveCount(1);
  await expect(page.getByTestId("dispatch-error")).toHaveCount(0);
});

test("settings: grouped, searchable, filterable; a suggestion jumps to its setting; holdout and merge-when-green change there", async ({ page }) => {
  await open(page, "#/p/quark");
  await page.getByTestId("nav-settings").click();
  await expect(page).toHaveURL(/#\/p\/quark\/settings$/);

  // Eight one-word groups down the left, General open first.
  const nav = page.getByTestId("settings-nav");
  await expect(nav.getByRole("link")).toHaveText(["General", "Repositories", "Connections", "Coordinator", "Dispatch", "Merging",
    "Notifications", "Lifecycle"]);
  await expect(page.getByTestId("settings-nav-general")).toHaveAttribute("aria-current", "page");
  await expect(page.getByTestId("setting-name")).toBeVisible();
  await expect(page.getByTestId("setting-holdout")).toHaveCount(0);

  // Search suggests sections, then settings; Enter jumps to the first and outlines it.
  const search = page.getByTestId("settings-search-input");
  await search.fill("merg");
  const suggestions = page.getByTestId("settings-search-suggestion");
  await expect(suggestions.first()).toContainText("Merging");
  await expect(suggestions.nth(1)).toContainText("Merge pull requests when checks pass");
  // While typing, the page shows every match across groups.
  await expect(page.getByTestId("settings-group-merging")).toBeVisible();
  await expect(page.getByTestId("settings-group-general")).toHaveCount(0);
  await search.press("ArrowDown");
  await search.press("Enter");
  await expect(page).toHaveURL(/#\/p\/quark\/settings\/merging\/merge-when-green$/);
  await expect(search).toHaveValue("");
  await expect(page.getByTestId("setting-merge-when-green")).toHaveAttribute("data-focused", "true");
  await expect(page.getByTestId("settings-delivery-mode")).toHaveText("Gated");
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/settings-jump.png` });

  // Words people use find a setting by another name.
  await search.fill("automerge");
  await expect(page.getByTestId("setting-merge-when-green")).toBeVisible();
  await search.press("Escape");
  await search.press("Escape");
  await expect(search).toHaveValue("");

  // Filters: what commits to the project repo, and what needs a look.
  await page.getByTestId("settings-filter-commits").click();
  await expect(page.getByTestId("settings-filter-commits")).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("[data-testid=settings-page] [data-testid^=setting-][id]")).toHaveCount(3);
  await expect(page.getByTestId("setting-dispatch-rules").getByTestId("settings-dispatch-summary")).toContainText(/\d+ rules? and \d+ default candidates?/);
  await page.getByTestId("settings-filter-attention").click();
  await expect(page.getByTestId("setting-holdout").getByTestId("setting-attention")).toContainText("firstmate");
  await page.getByTestId("settings-filter-all").click();

  // Holdout off is written to the daemon, and back on again.
  await page.getByTestId("settings-nav-merging").click();
  const gates = page.getByTestId("settings-source");
  await expect(gates).toHaveCount(2);
  const quark = page.getByTestId("settings-holdout-source").filter({ has: page.getByText("quark", { exact: true }) });
  await expect(quark.getByTestId("settings-holdout-state")).toHaveText("Runs 1 category: daemon-api");
  await quark.getByRole("switch").click();
  await expect(quark.getByTestId("settings-holdout-state")).toHaveText("Off (1 category not run)");
  let s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.verification.sources.find((v: { source: string }) => v.source === "quark").holdout.enabled).toBe(false);
  await expect(page.getByTestId("setting-holdout").getByTestId("setting-changed")).toBeVisible();
  await quark.getByRole("switch").click();
  await expect(quark.getByTestId("settings-holdout-state")).toHaveText("Runs 1 category: daemon-api");

  // The review loop is off until turned on; then its other switches show.
  const loop = page.getByTestId("review-loop-enabled").getByRole("switch");
  await expect(loop).toHaveAttribute("aria-checked", "false");
  await expect(page.getByTestId("review-loop-draft")).toHaveCount(0);
  await loop.click();
  await page.getByTestId("review-loop-draft").getByRole("switch").click();
  await expect(page.getByTestId("review-loop-draft").getByRole("switch")).toHaveAttribute("aria-checked", "false");
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.verification.review_loop).toMatchObject({ enabled: true, post_to_pr: true, draft: false, review: { enabled: true, reviewer: null }, verify: { enabled: true, verifier: null } });
  await expect(page.getByLabel("Verifier", { exact: true })).toContainText("Any of the project's agents");
  const cap = page.getByLabel("Ask me after", { exact: true });
  await expect(cap).toContainText("3 failed rounds in a row");
  const reviewer = page.getByLabel("Reviewer", { exact: true });
  await expect(reviewer).toContainText("A different agent than the author");
  if (process.env.SHOTS) await page.getByTestId("setting-review-loop").screenshot({ path: `${process.env.SHOTS}/review-loop.png` });
  await page.getByTestId("review-loop-draft").getByRole("switch").click();
  await loop.click();
  await expect(loop).toHaveAttribute("aria-checked", "false");

  // Merge when green flips and sticks on the daemon.
  const toggle = page.getByTestId("merge-when-green-toggle");
  const before = (await toggle.getAttribute("aria-checked")) === "true";
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", String(!before));
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.standing_approval).toBe(!before);

  // A merge cooldown waits after leaving draft; a named reviewer ends
  // it early, and clearing the reviewer sticks on the daemon.
  await page.getByTestId("setting-merge-cooldown").scrollIntoViewIfNeeded();
  await page.getByTestId("merge-cooldown-minutes").fill("5");
  await page.getByTestId("merge-cooldown-reviewer").fill("chatgpt-codex-connector[bot]");
  await page.getByTestId("merge-cooldown-save").click();
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.merge_cooldown_minutes).toBe(5);
  expect(s.merge_cooldown_reviewer).toBe("chatgpt-codex-connector[bot]");
  await page.getByTestId("merge-cooldown-reviewer").fill("");
  await page.getByTestId("merge-cooldown-save").click();
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.merge_cooldown_reviewer).toBeNull();
  expect(s.merge_cooldown_minutes).toBe(5);
  // A value outside 0-120 is not offered as a save.
  await page.getByTestId("merge-cooldown-minutes").fill("121");
  await expect(page.getByTestId("merge-cooldown-save")).toHaveCount(0);
  await page.getByTestId("merge-cooldown-minutes").fill("0");
  await page.getByTestId("merge-cooldown-save").click();
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.merge_cooldown_minutes).toBe(0);
  if (process.env.SHOTS) await page.getByTestId("setting-merge-cooldown").screenshot({ path: `${process.env.SHOTS}/merge-cooldown.png` });

  // Re-check before a merge defaults to Always; switching to the same-files
  // choice shows the files left out, and sticks on the daemon.
  await expect(page.getByTestId("recheck-before-merge-select")).toContainText("Always");
  await page.getByTestId("recheck-before-merge-select").click();
  await page.getByRole("option", { name: "Only when main changed the same files" }).click();
  await expect(page.getByTestId("recheck-before-merge-exempt")).toHaveValue("CHANGELOG.md");
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.merge_recheck).toBe("same_files");
  expect(s.merge_recheck_exempt).toEqual(["CHANGELOG.md"]);
  await page.getByTestId("recheck-before-merge-select").click();
  await page.getByRole("option", { name: "Always" }).click();
  s = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/settings")).json());
  expect(s.merge_recheck).toBe("always");

  // Gates are kept by the coordinator: a change is asked of it, in its inbox.
  await page.getByTestId("gates-ask").fill("Run the journeys on every PR");
  await page.getByTestId("gates-ask-send").click();
  await expect(page.getByTestId("gates-ask-sent")).toBeVisible();
  const a = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/automation")).json());
  expect(a.inbox.map((m: { body: string }) => m.body)).toContain("Verification gates: Run the journeys on every PR");

  // A search result for a whole editor opens its group.
  await search.fill("dispatch rules");
  await page.getByTestId("settings-open-dispatch").click();
  await expect(page).toHaveURL(/#\/p\/quark\/settings\/dispatch$/);
  await expect(page.getByTestId("dispatch-editor")).toBeVisible();
  // "/" goes to the search box.
  await page.getByRole("heading", { name: "Settings", exact: true }).click();
  await page.keyboard.press("/");
  await expect(search).toBeFocused();
});

test("settings: issue tracking and the cloud account live under Connections, not Repositories", async ({ page }) => {
  await open(page, "#/p/quark/settings/repositories");
  await expect(page.getByTestId("settings-group-repositories")).toBeVisible();
  await expect(page.getByTestId("setting-issue-tracking")).toHaveCount(0);
  await expect(page.getByTestId("setting-issue-sync")).toHaveCount(0);
  await expect(page.getByTestId("setting-github-token")).toHaveCount(0);

  // An older link that names Repositories still opens the setting, in its new group.
  await open(page, "#/p/quark/settings/repositories/issue-tracking");
  await expect(page.getByTestId("settings-nav-connections")).toHaveAttribute("aria-current", "page");
  await expect(page.getByTestId("setting-issue-tracking")).toBeVisible();
});

test("settings: repositories and local folders are added and removed after creation", async ({ page }) => {
  await open(page, "#/");
  const p = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Repos later", repos: [{ url: "https://github.com/quark-systems/website.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  await open(page, `#/p/${p.id}/settings/repositories`);
  const repos = page.getByTestId("project-repos");
  const chosen = repos.getByRole("list", { name: "Chosen repositories" }).locator("li");
  await expect(chosen).toHaveCount(1);
  await expect(chosen).toContainText("quark-systems/website");

  // A local folder typed as a path is cloned into the project and listed.
  const find = repos.getByRole("combobox", { name: "Find a repository" });
  await find.fill("/Users/matt/notes");
  await page.getByRole("option", { name: /Use \/Users\/matt\/notes/ }).click();
  await expect(chosen).toHaveCount(2);
  await expect(chosen.nth(1)).toContainText("local folder");
  let got = await page.evaluate(async (id) => (await fetch(`http://127.0.0.1:7392/v1/projects/${id}`)).json(), p.id);
  expect(got.repos.map((r: { name: string }) => r.name)).toEqual(["website", "notes"]);

  // Removing takes it out again.
  await repos.getByRole("button", { name: "Remove /Users/matt/notes" }).click();
  await expect(chosen).toHaveCount(1);
  got = await page.evaluate(async (id) => (await fetch(`http://127.0.0.1:7392/v1/projects/${id}`)).json(), p.id);
  expect(got.repos.map((r: { name: string }) => r.name)).toEqual(["website"]);

  // A repo with work on no remote is kept, and says why.
  await find.fill("/Users/matt/dirty");
  await page.getByRole("option", { name: /Use \/Users\/matt\/dirty/ }).click();
  await expect(chosen).toHaveCount(2);
  await repos.getByRole("button", { name: "Remove /Users/matt/dirty" }).click();
  await expect(page.getByTestId("project-repos-error")).toContainText("Kept:");
  await expect(chosen).toHaveCount(2);
});

test("metrics: the dashboard's Metrics tab shows how the work went and changes its window", async ({ page }) => {
  await open(page, "#/p/quark");
  await page.getByTestId("nav-metrics").click();
  await expect(page).toHaveURL(/#\/p\/quark\/metrics$/);

  await expect(page.getByTestId("metrics-coverage")).toContainText("Last 7 days");
  await expect(page.getByTestId("metrics-finished")).toContainText(/done, \d+ failed/);
  await expect(page.getByTestId("metrics-lead")).toBeVisible();
  await expect(page.getByTestId("metrics-day")).toHaveCount(7);
  await expect(page.getByTestId("metrics-spend")).toContainText("$20.73");
  await expect(page.getByTestId("metrics-spend-workers")).toContainText("$18.42");
  await expect(page.getByTestId("metrics-spend-models")).toContainText("claude-opus-5-5");
  await expect(page.getByTestId("metrics-coordinator-native")).toContainText("14");
  await expect(page.getByTestId("metrics-unavailable")).toHaveCount(0);

  await page.getByTestId("metrics-days-30").click();
  await expect(page.getByTestId("metrics-coverage")).toContainText("Last 30 days");
  await expect(page.getByTestId("metrics-day")).toHaveCount(30);
});

test("automation: add and remove a rule, change what reaches you while away", async ({ page }) => {
  await open(page, "#/p/quark");
  // Trigger rules and the away policy are in Settings › Notifications; the old link still opens it.
  await open(page, "#/p/quark/automation");
  await expect(page.getByTestId("settings-nav-notifications")).toHaveAttribute("aria-current", "page");

  // A rule: an invalid interval is refused with the daemon's reason, a valid one is listed.
  const rules = page.getByTestId("automation-rules");
  await page.getByTestId("automation-add-rule").click();
  const form = page.getByTestId("automation-rule-form");
  await form.getByLabel("Rule id").fill("nightly");
  await choose(page, form.getByLabel("Condition"), "Every interval");
  await form.getByLabel("Interval seconds").fill("0");
  await form.getByLabel("Wake note").fill("Check the nightly build.");
  await form.getByRole("button", { name: "Save rule" }).click();
  await expect(page.getByTestId("automation-rule-error")).toContainText("at least one second");
  await form.getByLabel("Interval seconds").fill("86400");
  await form.getByRole("button", { name: "Save rule" }).click();
  const nightly = page.getByTestId("automation-rule").filter({ hasText: "nightly" });
  await expect(nightly).toContainText("every day, then wake the coordinator");
  await expect(nightly.getByTestId("automation-rule-fires")).toHaveText("0 fires");
  await nightly.getByRole("button", { name: "Delete" }).click();
  await expect(rules.getByTestId("automation-rule").filter({ hasText: "nightly" })).toHaveCount(0);

  // The away policy: losing a decision is refused; sending done right away while away sticks.
  const away = page.getByTestId("automation-away");
  await expect(page.getByTestId("automation-posture")).toHaveText("Present");
  const decision = page.getByTestId("automation-route-decision");
  await expect(page.getByTestId("automation-posture-pick-away")).toHaveAttribute("data-state", "on");
  await decision.getByLabel("Decision away: wake the coordinator").click();
  await choose(page, decision.getByLabel("Decision away: you hear"), "Don't tell me");
  await away.getByRole("button", { name: "Save policy" }).click();
  await expect(page.getByTestId("automation-away-error")).toContainText("would reach no one");
  await decision.getByLabel("Decision away: wake the coordinator").click();
  await choose(page, decision.getByLabel("Decision away: you hear"), "Hold for my return");
  await choose(page, page.getByTestId("automation-route-done").getByLabel("Done away: you hear"), "Tell me now");
  await away.getByRole("button", { name: "Save policy" }).click();
  await expect(page.getByTestId("automation-away-error")).toHaveCount(0);
  const a = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/automation")).json());
  const overridden = a.away.routes.filter((r: { overridden: boolean }) => r.overridden);
  expect(overridden).toEqual([{ posture: "away", occasion: "done", wake: true, user: "notify", overridden: true }]);
});

test("overview: live status now, and what changed since you last looked", async ({ page }) => {
  await open(page, "#/p/quark");
  await page.getByTestId("nav-overview").click();
  await expect(page).toHaveURL(/#\/p\/quark\/overview$/);

  // The goal and four numbers up top, then every task, open ones first.
  await expect(page.getByTestId("overview-goal")).toBeVisible();
  await expect(page.getByTestId(/^overview-card-/)).toHaveCount(4);
  await expect(page.getByTestId("overview-card-workers").locator(".ov-card-value")).not.toHaveText("0");
  await expect(page.getByTestId("overview-card-workers")).toContainText("working");
  const tasks = page.getByTestId("overview-task");
  await expect(tasks.first()).not.toHaveAttribute("data-state", /done|failed/);
  await expect(tasks.filter({ hasText: "Event stream" })).toHaveCount(1);

  // Start from a clean slate, then a worker is cancelled and relaunched while we are away.
  await expect(page.getByTestId("overview-summary")).toBeVisible();
  const mark = page.getByTestId("overview-mark-read");
  if (await mark.isVisible()) await mark.click();
  await expect(page.getByTestId("overview-summary")).toHaveText("Nothing new.");
  await page.getByTestId("nav-settings").click();
  await expect(page).toHaveURL(/#\/p\/quark\/settings$/);
  await page.evaluate(async () => {
    const base = "http://127.0.0.1:7392/v1";
    const all: { id: string; state: string; title: string }[] = await (await fetch(`${base}/projects/quark/tasks`)).json();
    const t = all.find((x) => x.title.startsWith("Event stream"))!;
    await fetch(`${base}/tasks/${t.id}:cancel`, { method: "POST" });
    await fetch(`${base}/tasks/${t.id}:relaunch`, { method: "POST" });
  });

  await page.getByTestId("nav-overview").click();
  await expect(page.getByTestId("overview-digest")).toContainText("Since you last looked");
  // A cancel is on purpose, so it is not counted as a failure.
  await expect(page.getByTestId("overview-summary")).toHaveText("1 worker started.");
  const highlights = page.getByTestId("overview-highlight");
  await expect(highlights).toHaveCount(1);
  await expect(highlights.first()).toHaveAttribute("data-kind", "spawned");
  await highlights.first().getByRole("link", { name: "Event stream" }).click();
  await expect(page).toHaveURL(/#\/t\//);
  await expect(page.getByTestId("task-state")).toBeVisible();

  // The next visit starts where this one began.
  await page.goBack();
  await expect(page.getByTestId("overview-summary")).toHaveText("Nothing new.");
});

test("switching a project's persona relabels its board, chat and workers", async ({ page }) => {
  await open(page, "#/p/quark");
  const chat = page.getByTestId("coordinator-chat");
  await expect(chat.getByLabel("Message the coordinator")).toBeVisible();
  await expect(page.getByTestId("persona-picker")).toHaveText(/^Default/);

  await choose(page, page.getByTestId("persona-picker"), "Kitchen brigade");
  await expect(chat.getByLabel("Message the expo")).toBeVisible();
  // The left list names the project on its one row; who that row opens is in the row's hover text.
  const row = page.getByRole("navigation", { name: "Projects" }).getByRole("region", { name: "Quark MVP" }).getByTestId("ll-coordinator");
  await expect(row.getByTitle("Quark MVP — Expo")).toBeVisible();
  await expect(page.getByTestId("nav-memory")).toContainText("Recipe book");
  await page.getByTestId("nav-work").click();
  await expect(page.getByTestId("col-needs_decision")).toContainText("Needs chef's call");

  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  await expect(page.getByLabel("Message the line cook")).toBeVisible();

  // Following the default again brings the neutral names back.
  await open(page, "#/p/quark");
  await choose(page, page.getByTestId("persona-picker"), "Default (Plain)");
  await expect(chat.getByLabel("Message the coordinator")).toBeVisible();
  await page.getByTestId("nav-work").click();
  await expect(page.getByTestId("col-needs_decision")).toContainText("Needs decision");
});

test("settings: pick the project's persona", async ({ page }) => {
  await open(page, "#/p/quark/settings");
  const picker = page.getByTestId("setting-persona").getByTestId("persona-picker");
  await expect(picker).toHaveText(/^Default/);
  await choose(page, picker, "Nautical");
  await expect(page.getByTestId("setting-persona").getByTestId("setting-changed")).toBeVisible();
  const p = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/persona")).json());
  expect(p.project_override).toBe("nautical");
  await open(page, "#/p/quark");
  await expect(page.getByTestId("coordinator-chat").getByLabel("Message the first mate")).toBeVisible();
  await choose(page, page.getByTestId("persona-picker"), "Default (Plain)");
  await expect(page.getByTestId("coordinator-chat").getByLabel("Message the coordinator")).toBeVisible();
});

test("settings: pick the project's icon and its colour, see them in the left list, and reset them", async ({ page }) => {
  await open(page, "#/p/quark/settings");
  const picker = page.getByTestId("setting-icon").getByTestId("project-icon");
  const mark = page.getByRole("navigation", { name: "Projects" }).getByRole("region", { name: "Quark MVP" }).getByTestId("ll-coordinator").locator("svg.project-icon");
  const saved = () => page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark")).json());

  // Nothing chosen: the default glyph in the default colour, and nothing to reset.
  await expect(picker.getByRole("radio", { name: "cube" })).toBeChecked();
  await expect(picker.getByRole("radio", { name: "slate" })).toBeChecked();
  await expect(picker.getByTestId("project-icon-reset")).toHaveCount(0);
  await expect(mark).toHaveAttribute("stroke", "var(--fg-dim)");
  await expect(mark.locator("circle")).toHaveCount(0);

  // Search finds a glyph by what it stands for; each pick is saved as it is made and the left list follows.
  const glyphs = picker.getByRole("radiogroup", { name: "Icon", exact: true }).getByRole("radio");
  await picker.getByLabel("Search icons").fill("launch");
  await expect(glyphs).toHaveCount(1);
  await picker.getByRole("radio", { name: "rocket" }).click();
  await expect(picker.getByRole("radio", { name: "rocket" })).toBeChecked();
  await picker.getByRole("radio", { name: "violet" }).click();
  await expect(picker.getByRole("radio", { name: "violet" })).toBeChecked();
  await expect(picker.getByRole("alert")).toHaveCount(0);
  expect(await saved()).toMatchObject({ icon: "rocket", icon_color: "violet" });
  await expect(mark).toHaveAttribute("stroke", "var(--violet)");
  await expect(mark.locator("circle")).toHaveCount(1); // the rocket's window

  // The same label names the project everywhere: its header (on every tab) and its All projects card.
  const titleMark = page.getByTestId("project-title").locator("svg.project-icon");
  await expect(titleMark).toHaveAttribute("stroke", "var(--violet)");
  await expect(titleMark.locator("circle")).toHaveCount(1);
  await page.getByTestId("nav-overview").click();
  await expect(page.getByTestId("project-title")).toContainText("Quark MVP");
  await expect(titleMark).toHaveAttribute("stroke", "var(--violet)");
  await page.evaluate(() => { location.hash = "#/"; });
  const card = page.getByTestId("project-card").filter({ hasText: "Quark MVP" });
  await expect(card.getByTestId("project-label").locator("svg.project-icon")).toHaveAttribute("stroke", "var(--violet)");
  await page.evaluate(() => { location.hash = "#/p/quark/settings"; });

  // A search that finds nothing says so; clearing it brings every glyph back.
  await picker.getByLabel("Search icons").fill("zeppelin");
  await expect(picker).toContainText("No icon matches “zeppelin”.");
  await picker.getByLabel("Search icons").fill("");
  await expect(glyphs).toHaveCount(37);

  // Reset puts the default back, in the daemon and in the left list.
  await picker.getByTestId("project-icon-reset").click();
  await expect(picker.getByTestId("project-icon-reset")).toHaveCount(0);
  await expect(picker.getByRole("radio", { name: "cube" })).toBeChecked();
  expect(await saved()).toMatchObject({ icon: null, icon_color: null });
  await expect(mark).toHaveAttribute("stroke", "var(--fg-dim)");
});

test("hosts: every host's health, telemetry, Projects and worktrees, and a Project's slice on its dashboard", async ({ page }) => {
  await open(page, "#/");
  await page.getByTestId("nav-hosts").click();
  await expect(page).toHaveURL(/#\/hosts$/);

  const host = page.getByTestId("host");
  await expect(host).toHaveCount(1);
  await expect(host).toContainText("MacBook Pro");
  await expect(page.getByTestId("host-health")).toContainText("Healthy");
  await expect(page.getByTestId("host-cpu").locator("svg")).toBeVisible();
  await expect(page.getByTestId("host-quark-disk")).toContainText("event log");
  await expect(page.getByTestId("host-project").first()).toContainText("Quark");
  await expect(page.getByTestId("host-worktrees")).toContainText("in use");
  await page.getByTestId("hosts-hours-24").click();
  await expect(page.getByTestId("hosts-hours-24")).toHaveAttribute("aria-pressed", "true");

  // A Project links to its dashboard, whose Overview and Metrics carry its slice of the host.
  await page.getByTestId("host-project").first().getByRole("link").click();
  await expect(page).toHaveURL(/#\/p\/quark\/overview$/);
  await expect(page.getByTestId("overview-hosts").getByTestId("project-host")).toContainText("of the host");
  await page.getByTestId("nav-metrics").click();
  await expect(page.getByTestId("metrics-hosts").getByTestId("project-host-memory").locator("svg")).toBeVisible();
});

test("issues: filter, see what an issue waits for, and start a worker once nothing does", async ({ page }) => {
  await open(page, "#/p/quark");
  await page.getByTestId("nav-issues").click();
  await expect(page).toHaveURL(/#\/p\/quark\/issues$/);
  await expect(page.getByTestId("beads-strip")).toContainText("Issues built in (Beads) for this project");

  // Ready work first, highest priority first; j moves the selection.
  const chips = page.getByRole("group", { name: "Filter issues" });
  const rows = page.getByTestId("issue-row");
  await expect(chips.getByRole("button", { name: "Ready 4" })).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(4);
  await expect(rows.first()).toContainText("qk-41");
  await expect(rows.first()).toContainText("feature · ready · GitHub #58");
  await expect(rows.first()).toHaveAttribute("aria-current", "true");
  await page.keyboard.press("j");
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-37$/);

  // Blocked issues name what they wait for; the detail lists each blocker, an open decision as waiting on you.
  await chips.getByRole("button", { name: "Blocked 2" }).click();
  await expect(chips.getByRole("button", { name: "Blocked 2" })).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(2);
  await expect(rows.first()).toContainText("blocked by qk-d14: Switch slice 2 to native?, qk-43: Slice 2 switch PR · GitHub #61");
  await rows.first().click();
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-44$/);
  const detail = page.getByTestId("issue-detail");
  await expect(detail.getByRole("heading", { name: "Start the slice 3 shadow window" })).toBeVisible();
  await expect(detail.getByRole("link", { name: "#61" })).toHaveAttribute("href", "https://github.com/quark-systems/quark/issues/61");
  const blockers = detail.getByRole("region", { name: "Blocked by" }).getByTestId("issue-link");
  await expect(blockers).toHaveCount(2);
  await expect(blockers.first()).toContainText("qk-d14 · Switch slice 2 to native?");
  await expect(blockers.first()).toContainText("waiting on you");
  await expect(blockers.nth(1)).toContainText("qk-43 · Slice 2 switch PR");
  await expect(blockers.nth(1)).toContainText("in progress");
  await expect(detail).toContainText("Unblocks qk-45 (Start the slice 4 shadow window).");
  await expect(detail.getByTestId("start-worker")).toBeDisabled();
  await expect(detail.getByTestId("start-worker")).toHaveText("Start a worker · waits for qk-d14: Switch slice 2 to native?, qk-43: Slice 2 switch PR");

  // A blocker opens in place, even a decision, which is under no filter.
  await blockers.first().click();
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-d14$/);
  await expect(detail.getByRole("heading", { name: "Switch slice 2 to native?" })).toBeVisible();

  // Ready work starts a worker through the coordinator, whose chat opens beside the issue.
  await chips.getByRole("button", { name: /^Ready/ }).click();
  await rows.first().click();
  await expect(detail.getByRole("heading", { name: "Next-attention shortcut in the app" })).toBeVisible();
  await detail.getByTestId("start-worker").click();
  await expect(detail.getByTestId("start-worker")).toHaveText("Sent to the coordinator");
  await detail.getByRole("button", { name: "Ask the coordinator" }).click();
  const chat = page.getByTestId("coordinator-chat");
  await expect(chat.getByLabel("Message the coordinator")).toBeFocused();
  await expect(chat).toContainText("Start a worker on qk-41: Next-attention shortcut in the app");
});

test("issues: draft new issues with the coordinator, refine them, and create them", async ({ page }) => {
  await open(page, "#/p/quark/issues");
  await expect(page.getByTestId("issue-row").first()).toBeVisible();
  await page.keyboard.press("n");
  const drawer = page.getByRole("dialog", { name: "New issue" });
  await expect(drawer).toContainText("Nothing is created until you accept");
  const input = drawer.getByLabel("Refine the issues");
  await expect(input).toBeFocused();
  await expect(input).toHaveAttribute("placeholder", "Refine: split, merge, change priority, add detail…");

  // The first message opens a draft; the coordinator's drafts arrive in its reply.
  await input.fill("When a worker's PR goes red after I've already looked at it, I don't find out until I open the PR center. It should come back into Needs you, and on my phone too.");
  await input.press("Enter");
  const drafts = drawer.getByTestId("draft-issue");
  await expect(drawer.getByTestId("draft-waiting")).toBeVisible();
  await expect(drafts).toHaveCount(2);
  await expect(drawer.getByTestId("draft-waiting")).toHaveCount(0);
  await expect(drawer).toContainText("I read this as two pieces of work");
  await expect(drafts.first()).toContainText("new · 1");
  await expect(drafts.first()).toContainText("A PR that goes red asks for attention again");
  await expect(drafts.first()).toContainText("syncs to quark-systems/quark");
  await expect(drawer.getByLabel("Priority of new 1")).toHaveValue("1");
  await expect(drafts.nth(1)).toContainText("blocked by new · 1");
  await expect(drawer).toContainText("Related, not merged in: qk-41: Next-attention shortcut in the app.");

  // Later messages refine the drafts in place.
  await input.fill("Make the first one P0 and label both attention.");
  await input.press("Enter");
  await expect(drawer.getByLabel("Priority of new 1")).toHaveValue("0");
  await expect(drafts.nth(1)).toContainText("attention");
  await expect(drawer.getByRole("button", { name: "Create 2 issues" })).toBeEnabled();

  // Closing keeps the draft: it comes back with the drawer.
  await drawer.getByRole("button", { name: "Close" }).click();
  await expect(drawer).toHaveCount(0);
  await page.getByRole("button", { name: "New issue" }).click();
  await expect(drafts).toHaveCount(2);
  await expect(drawer.getByLabel("Priority of new 1")).toHaveValue("0");

  // A title is edited in place, then both are created and the first is selected.
  await drafts.nth(1).getByRole("button", { name: "Push a phone notification when a PR goes red" }).click();
  await drawer.getByLabel("Title of new 2").fill("Phone notification when a PR goes red");
  await drawer.getByLabel("Title of new 2").press("Enter");
  await expect(drafts.nth(1)).toContainText("Phone notification when a PR goes red");
  await drawer.getByRole("button", { name: "Create 2 issues" }).click();
  await expect(drawer).toHaveCount(0);
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-47$/);
  const detail = page.getByTestId("issue-detail");
  await expect(detail.getByRole("heading", { name: "A PR that goes red asks for attention again" })).toBeVisible();
  await expect(detail).toContainText("bug · P0");
  await expect(page.getByTestId("issue-row").first()).toContainText("qk-47");
  await expect(page.getByTestId("issue-row").first()).toHaveAttribute("aria-current", "true");

  // The daemon created both, the second waiting for the first, as edited.
  const second = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/issues/qk-48")).json());
  expect(second).toMatchObject({ title: "Phone notification when a PR goes red", blocked_by: ["qk-47"], labels: ["repo:quark", "attention"], blocked: true });
});

test("memory: keep a learning for all projects, and browse this project's Beads memories and decisions", async ({ page }) => {
  // Without Beads, "This project" means memory/ in the Project repo.
  await open(page, "#/p/website/memory");
  const detail = page.getByTestId("memory-detail");
  const rows = page.getByTestId("memory-row");
  await expect(detail).toContainText("The marketing site's images go through the CDN's resize endpoint");
  await expect(detail).toContainText("Proposed · learning");
  const scope = detail.getByRole("group", { name: "Who should know" });
  await expect(scope).toContainText("This project · memory/ in the Project repo");
  await expect(scope.getByLabel(/This project/)).toBeChecked();
  await scope.getByLabel(/All my projects/).check();
  await detail.getByRole("button", { name: "Accept", exact: true }).click();
  await expect(page.getByTestId("memory-list")).toContainText("Nothing to review");

  await page.getByRole("button", { name: /^All projects/ }).click();
  const kept = rows.filter({ hasText: "The marketing site's images" });
  await expect(kept).toContainText("from Website refresh");
  const state = await page.evaluate(async () => {
    const get = async (path: string) => (await fetch("http://127.0.0.1:7392" + path)).json();
    return { shared: await get("/v1/memory"), entries: await get("/v1/projects/website/memory"), proposals: await get("/v1/projects/website/memory/proposals") };
  });
  expect(state.shared.find((u: any) => u.text.startsWith("The marketing site's images"))).toMatchObject({ project_id: "website" });
  expect(state.entries).toHaveLength(1);
  expect(state.proposals.find((m: any) => m.id === "mp-3")).toMatchObject({ state: "accepted" });

  // With Beads, this project's memory is its Beads memories, each forgotten by pressing twice.
  await open(page, "#/p/quark/memory");
  await page.getByRole("button", { name: /^This project/ }).click();
  const one = rows.filter({ hasText: "One task, one PR against main" });
  await expect(one).toContainText("one-task-one-pr");
  await expect(page.getByTestId("memory-list")).toContainText("Accepted memory is a Beads record in the repo.");
  await one.click();
  await expect(detail).toContainText("Beads memory");
  await detail.getByTestId("memory-forget").click();
  await expect(detail.getByTestId("memory-forget")).toHaveText("Forget? Press again");
  await detail.getByTestId("memory-forget").click();
  await expect(one).toHaveCount(0);

  // Decisions are read-only here and open in the Issues tab.
  await page.getByRole("button", { name: /^Decisions/ }).click();
  await rows.filter({ hasText: "Switch slice 2 to native?" }).click();
  await detail.getByRole("link", { name: "Open in Issues" }).click();
  await expect(page).toHaveURL(/#\/p\/quark\/issues\/qk-d14$/);
});

test("issues: a new project keeps its issues built in, with a way to pick a tracker", async ({ page }) => {
  await open(page, "#/");
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Built in check", repos: [{ url: "git@github.com:acme/web.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  await open(page, `#/p/${proj.id}/issues`);
  await expect(page.getByTestId("beads-strip")).toContainText("Issues built in (Beads) for this project");
  await expect(page.getByRole("button", { name: "Sync now" })).toHaveCount(0);
  await page.getByTestId("issue-tracking-settings").click();
  await expect(page).toHaveURL(new RegExp(`#/p/${proj.id}/settings/connections/issue-tracking$`));
  await expect(page.getByTestId("setting-issue-tracking")).toBeVisible();
});

test("issue tracking: a project switches to GitHub Issues after a preview", async ({ page }) => {
  await open(page, "#/");
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Tracker check", repos: [{ url: "git@github.com:acme/web.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  await open(page, `#/p/${proj.id}/settings/connections/issue-tracking`);
  const row = page.getByTestId("setting-issue-tracking");
  await expect(row.getByTestId("issue-tracking-current")).toContainText("Built in (Beads)");

  await row.getByRole("radio", { name: /GitHub Issues/ }).click();
  await expect(row.getByLabel("GitHub repository")).toHaveValue("acme/web");
  await row.getByTestId("issue-tracking-preview-button").click();
  await expect(row.getByTestId("issue-tracking-preview")).toContainText("No open issues to move; the project switches to GitHub Issues.");
  await expect(row.getByTestId("issue-tracking-move")).toHaveText("Switch");
  await row.getByTestId("issue-tracking-move").click();
  await expect(row.getByTestId("issue-tracking-current")).toContainText("GitHub Issues in acme/web");
  await expect(row.getByTestId("issue-tracking-health")).toContainText("Issues are kept in acme/web");

  // Decision records are a setting of the same tracker: saved, nothing moves.
  await row.getByTestId("issue-tracking-record-decisions").check();
  await row.getByTestId("issue-tracking-save").click();
  await expect(row.getByTestId("issue-tracking-save")).toHaveCount(0);
  await page.reload();
  await expect(page.getByTestId("setting-issue-tracking").getByTestId("issue-tracking-record-decisions")).toBeChecked();

  // Labels from an earlier sync become GitHub's own after a check.
  const again = page.getByTestId("setting-issue-tracking");
  await again.getByText("Labels", { exact: true }).click();
  await again.getByTestId("issue-tracking-relabel-preview").click();
  await expect(again.getByTestId("issue-tracking-relabel-report")).toContainText("Would change the labels on 2 issues and delete type::feature");
  await expect(again.getByTestId("issue-tracking-relabel-report")).toContainText("type::feature, priority::high, mvp → enhancement, P1, mvp");
  await again.getByTestId("issue-tracking-relabel-fix").click();
  await expect(again.getByTestId("issue-tracking-relabel-report")).toContainText("Changed the labels on 2 issues");
  await again.getByTestId("issue-tracking-relabel-preview").click();
  await expect(again.getByTestId("issue-tracking-relabel-report")).toContainText("Every label is already in this scheme.");

  await open(page, `#/p/${proj.id}/issues`);
  await expect(page.getByTestId("beads-strip")).toContainText("Issues in GitHub Issues in acme/web");
});

test("issue tracking: a project moves to a Jira project with its API token, then maps a status", async ({ page }) => {
  await open(page, "#/");
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Jira check", repos: [{ url: "git@github.com:acme/jira.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  await open(page, `#/p/${proj.id}/settings/connections/issue-tracking`);
  const row = page.getByTestId("setting-issue-tracking");
  await row.getByRole("radio", { name: /Jira/ }).click();
  await row.getByLabel("Jira site").fill("https://acme.atlassian.net");
  await row.getByLabel("Project key").fill("qrk");
  await row.getByLabel("Atlassian account email").fill("matt@acme.io");
  // Without a token the preview says what is missing.
  await row.getByTestId("issue-tracking-preview-button").click();
  await expect(row).toContainText("no Jira token");
  await row.getByTestId("issue-tracking-jira-token-set").click();
  await row.getByTestId("issue-tracking-jira-token-input").fill("ATATT3xFfGF0abcd");
  await row.getByTestId("issue-tracking-jira-token-save").click();
  await expect(row.getByTestId("issue-tracking-jira-token-state")).toContainText("ends in abcd");
  await row.getByTestId("issue-tracking-preview-button").click();
  await expect(row.getByTestId("issue-tracking-preview")).toContainText("the project switches to Jira");
  await row.getByTestId("issue-tracking-move").click();
  await expect(row.getByTestId("issue-tracking-current")).toContainText("Jira project QRK on acme.atlassian.net");
  await expect(row.getByTestId("issue-tracking-health")).toContainText("as matt@acme.io");

  // A status mapping for the same project saves without a move.
  await row.getByRole("button", { name: "Status mapping" }).click();
  await row.getByLabel("In progress").fill("In Review");
  if (process.env.SHOT) await row.screenshot({ path: process.env.SHOT });
  await row.getByTestId("issue-tracking-save").click();
  await expect(row.getByTestId("issue-tracking-save")).toHaveCount(0);
  const saved = await page.evaluate(async (id) => (await fetch(`http://127.0.0.1:7392/v1/projects/${id}/issue-tracking`)).json(), proj.id);
  expect(saved.jira).toMatchObject({ project: "QRK", statuses: { in_progress: "In Review" } });
});

test("issue tracking: a project moves to a Linear team with its API key", async ({ page }) => {
  await open(page, "#/");
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Linear check", repos: [{ url: "git@github.com:acme/linear.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  await open(page, `#/p/${proj.id}/settings/connections/issue-tracking`);
  const row = page.getByTestId("setting-issue-tracking");
  await row.getByRole("radio", { name: /Linear/ }).click();
  await row.getByLabel("Team key").fill("eng");
  await row.getByTestId("issue-tracking-linear-token-set").click();
  await row.getByTestId("issue-tracking-linear-token-input").fill("lin_api_wxyz");
  await row.getByTestId("issue-tracking-linear-token-save").click();
  await expect(row.getByTestId("issue-tracking-linear-token-state")).toContainText("ends in wxyz");
  await row.getByTestId("issue-tracking-preview-button").click();
  await expect(row.getByTestId("issue-tracking-preview")).toContainText("the project switches to Linear");
  await row.getByTestId("issue-tracking-move").click();
  await expect(row.getByTestId("issue-tracking-current")).toContainText("Linear team ENG");
  await row.getByText("Webhook", { exact: true }).click();
  await row.getByTestId("issue-tracking-webhook-make").click();
  await expect(row.getByTestId("issue-tracking-webhook-path")).toHaveValue(`/v1/hooks/issues/${proj.id}`);
  await expect(row.getByTestId("issue-tracking-webhook-secret")).toHaveValue(/^[0-9a-f]{64}$/);
  await expect(row.getByTestId("issue-tracking-webhook-how")).toContainText("ENG team");

  await open(page, `#/p/${proj.id}/issues`);
  await expect(page.getByTestId("beads-strip")).toContainText("Issues in Linear team ENG");
});

test("worker view: the project panel's edge drags wider, is remembered, and resets on double-click", async ({ page }) => {
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  const panel = page.getByTestId("project-panel");
  await expect(panel.getByTestId("worker-view")).toBeVisible();
  const before = (await panel.boundingBox())!.width;
  const handle = (await page.getByTestId("panel-resizer").boundingBox())!;
  await page.mouse.move(handle.x + handle.width / 2, handle.y + 200);
  await page.mouse.down();
  await page.mouse.move(handle.x - 200, handle.y + 200, { steps: 5 });
  await page.mouse.up();
  const wider = (await panel.boundingBox())!.width;
  expect(wider).toBeGreaterThan(before + 150);
  if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT });

  await page.reload();
  await expect.poll(async () => (await panel.boundingBox())!.width).toBeCloseTo(wider, -1);

  await page.getByTestId("panel-resizer").dblclick();
  await expect.poll(async () => (await panel.boundingBox())!.width).toBeCloseTo(before, -1);
});

test("project lifecycle: archive hides a project, Archived brings it back, delete needs its name", async ({ page, request }) => {
  const proj = await (await request.post("http://127.0.0.1:7392/v1/projects", { data: { name: "Old experiment" } })).json();
  await open(page, `#/p/${proj.id}/settings/lifecycle`);
  const list = page.getByRole("navigation", { name: "Projects" });
  await expect(list.getByRole("region", { name: "Old experiment" })).toBeVisible();

  const life = page.getByTestId("setting-archive");
  await life.getByTestId("archive-project").click();
  await expect(page.getByTestId("project-archived")).toBeVisible();
  await expect(list.getByRole("region", { name: "Old experiment" })).toHaveCount(0);

  // All projects hides it unless Archived is chosen, where it can be brought back.
  await open(page, "#/");
  await expect(page.getByTestId("project-card").filter({ hasText: "Old experiment" })).toHaveCount(0);
  await page.getByTestId("home-projects-archived").click();
  const card = page.getByTestId("project-card").filter({ hasText: "Old experiment" });
  await expect(card).toContainText("Archived");
  await card.getByTestId("unarchive-project").click();
  await expect(list.getByRole("region", { name: "Old experiment" })).toBeVisible();

  // Delete is offered only once the name is typed exactly.
  await open(page, `#/p/${proj.id}/settings/lifecycle`);
  await life.getByTestId("delete-project").click();
  const confirm = life.getByTestId("delete-confirm");
  await expect(confirm).toBeDisabled();
  await life.getByTestId("delete-confirm-name").fill("old experiment");
  await expect(confirm).toBeDisabled();
  await life.getByTestId("delete-confirm-name").fill("Old experiment");
  await confirm.click();
  await expect(page).toHaveURL(/#\/$/);
  await expect(list.getByRole("region", { name: "Old experiment" })).toHaveCount(0);
  const all = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects?include_archived=true")).json());
  expect(all.map((p: any) => p.id)).not.toContain(proj.id);
});

test("finished workers can be cleared one at a time or a column at once", async ({ page }) => {
  await open(page, "#/p/quark/work");
  // Two failed workers, one with work that has not landed.
  const ids = await page.evaluate(async () => {
    const d = "http://127.0.0.1:7392";
    const post = (p: string, body?: unknown) => fetch(d + p, { method: "POST", headers: { "content-type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    const titles = ["Retry the flaky login test", "Fix the unpushed release branch"];
    for (const text of titles) await post("/v1/coordinators/quark/messages", { text });
    let found: any[] = [];
    for (let i = 0; i < 50 && found.length < 2; i++) {
      await new Promise((r) => setTimeout(r, 50));
      found = (await (await fetch(d + "/v1/projects/quark/tasks")).json()).filter((t: any) => titles.includes(t.title));
    }
    for (const t of found) await post(`/v1/tasks/${t.id}:cancel`);
    return Object.fromEntries(found.map((t: any) => [t.title, t.id]));
  });
  const cancelled = page.getByTestId("col-cancelled");
  await expect(cancelled.getByTestId("task-card")).toHaveCount(2);

  // A column at once: the one holding unpushed work stays and says why.
  await cancelled.getByTestId("clear-cancelled").click();
  await cancelled.getByTestId("clear-cancelled").click();
  await expect(cancelled.getByTestId("clear-cancelled-note")).toContainText(
    "Cleared 1 cancelled worker. Kept Fix the unpushed release branch: its worktree has 2 unpushed commits.");
  await expect(cancelled.getByTestId("discard-cancelled")).toBeVisible();
  await expect(cancelled.getByTestId("task-card")).toHaveText([/Fix the unpushed release branch/]);

  // One at a time, from the worker: it refuses while work has not landed.
  await cancelled.getByTestId("task-card").click();
  await page.getByTestId("clear").click();
  await page.getByTestId("confirm-clear").click();
  await expect(page.getByRole("alert")).toContainText("2 unpushed commits");
  // Relaunched, it is working again and cannot be cleared.
  await page.getByTestId("relaunch").click();
  await expect(page.getByTestId("task-state")).toHaveText("Running");
  await expect(page.getByTestId("clear")).toHaveCount(0);
  await expect(page.getByTestId("discard")).toHaveCount(0);

  // Cancelled again, its work can be discarded on purpose, behind a confirmation.
  await page.getByTestId("cancel").click();
  await page.getByTestId("confirm-cancel").click();
  await expect(page.getByTestId("task-state")).toHaveText("Cancelled");
  await page.getByTestId("clear").click();
  await page.getByTestId("confirm-clear").click();
  await page.getByTestId("discard").click();
  await page.getByTestId("confirm-discard").click();
  await expect(page.getByTestId("worker-cleared")).toBeVisible();

  // A done worker clears from its view; its page then says so.
  await open(page, `#/t/${ids["Retry the flaky login test"]}`);
  await expect(page.getByTestId("worker-cleared")).toContainText("Cleared");
  await open(page, "#/p/quark/work");
  await page.getByTestId("task-card").filter({ hasText: "Daemon skeleton" }).click();
  await page.getByTestId("clear").click();
  await page.getByTestId("confirm-clear").click();
  // Cleared, its terminal is gone and its whole transcript fills the center, read only.
  await expect(page.getByTestId("worker-cleared")).toContainText("Its terminal was closed");
  const kept = page.getByTestId("cleared-transcript");
  await expect(kept).toContainText("read only");
  await expect(kept).toContainText("Task contract: Daemon skeleton.");
  await expect(kept).toContainText("The daemon skeleton is in place");
  await expect(page.getByTestId("terminal")).toHaveCount(0);
  await expect(page.getByTestId("worker-composer")).toHaveCount(0);
  await expect(page.getByTestId("clear")).toHaveCount(0);
  await expect(page.getByTestId("task-state")).toHaveText("Done");
  // Its brief and why this agent stay in the work pane.
  await page.getByRole("tab", { name: "Why this agent" }).click();
  await expect(page.getByTestId("why-summary")).toContainText("the coordinator picked claude-code");
  // Opened again later, it reads the same.
  await page.reload();
  await expect(page.getByTestId("cleared-transcript")).toContainText("The daemon skeleton is in place");
  await open(page, "#/p/quark/work");
  await expect(page.getByTestId("col-done")).not.toContainText("Daemon skeleton");
});

test("prompt boxes take pasted images and picked or dropped files, and send their paths", async ({ page }) => {
  await open(page, "#/p/quark");
  const chat = page.getByTestId("coordinator-chat");
  const box = chat.getByLabel("Message the coordinator");
  await box.fill("What is wrong here?");
  // A screenshot pasted from the system clipboard arrives as image.png.
  await box.evaluate((el) => {
    const png = Uint8Array.from(atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="), (c) => c.charCodeAt(0));
    const dt = new DataTransfer();
    dt.items.add(new File([png], "image.png", { type: "image/png" }));
    el.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
  });
  const chips = chat.getByTestId("attachments");
  await expect(chips).toContainText(/pasted-\d{8}-\d{6}\.png/);
  await expect(chips.getByRole("button", { name: /Preview pasted-/ })).toBeVisible();
  // Any file can be picked too.
  await chat.locator("input[type=file]").setInputFiles({ name: "crash.log", mimeType: "text/plain", buffer: Buffer.from("panic at line 4") });
  await expect(chips).toContainText("crash.log");
  // Like drafts, attachments survive a reload.
  await page.reload();
  await expect(chat.getByTestId("attachments")).toContainText("crash.log");
  await chat.getByRole("button", { name: "Remove crash.log" }).click();
  await expect(chips).not.toContainText("crash.log");
  await box.press("Enter");
  const sent = chat.locator(".msg", { hasText: "What is wrong here?" }).last();
  await expect(sent).toContainText(/Attached file:\s*- \/home\/mock\/\.quark\/attachments\/quark\/att-\w+\/pasted-\d{8}-\d{6}\.png/);
  await expect(chat.getByTestId("attachments")).toHaveCount(0);

  // Files dropped on a worker's message box go with the message.
  await page.getByTestId("nav-work").click();
  await page.getByTestId("task-card").filter({ hasText: "Event stream" }).click();
  const steer = page.locator(".composer.steer");
  await steer.evaluate((el) => {
    const dt = new DataTransfer();
    dt.items.add(new File(["a,b\n1,2\n"], "numbers.csv", { type: "text/csv" }));
    el.dispatchEvent(new DragEvent("dragover", { dataTransfer: dt, bubbles: true, cancelable: true }));
    el.dispatchEvent(new DragEvent("drop", { dataTransfer: dt, bubbles: true, cancelable: true }));
  });
  await expect(steer.getByTestId("attachments")).toContainText("numbers.csv");
  await steer.getByRole("button", { name: "Send" }).click();
  await expect(steer.getByRole("status")).toHaveText("Delivered to the worker's inbox");
  await page.getByTestId("worker-view").getByRole("tab", { name: "Transcript" }).click();
  await expect(page.getByTestId("transcript")).toContainText(/Attached file:\s*- \S+\/numbers\.csv/);
});

test("Stop interrupts the coordinator from its header", async ({ page }) => {
  await open(page, "#/p/website");
  const stop = page.getByTestId("coordinator-chat").getByTestId("coordinator-stop");
  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(":interrupt"));
  await stop.click();
  await asked;
  await expect(stop).toBeDisabled();
  await expect(stop).toHaveText("Stopped");
});

test("dispatch: projects follow the app-wide rules until they have their own, copy rules and reset", async ({ page }) => {
  await open(page, "#/p/website/dispatch");
  const origin = page.getByTestId("dispatch-origin");
  const rows = page.getByTestId("dispatch-row");
  const save = page.getByTestId("dispatch-save");
  const reset = page.getByTestId("dispatch-reset");

  // A project created without rules of its own follows the default rules: the recommended tiers.
  await expect(origin).toContainText("This project follows the app-wide rules in Dispatch");
  await expect(rows).toHaveText([/Trivial/, /Standard/, /Complex/, /Scout/, /Default/]);
  await expect(reset).toHaveCount(0);

  // The default rules are edited on their own screen; saving them makes them yours.
  await page.getByTestId("dispatch-defaults-link").click();
  await expect(page).toHaveURL(/#\/dispatch$/);
  await expect(page.getByRole("heading", { name: "Dispatch" })).toBeVisible();
  await expect(origin).toContainText("Quark's recommended tiers");
  await expect(page.getByRole("tab", { name: "Test" })).toHaveCount(0);
  const editor = page.getByTestId("dispatch-candidate-editor");
  const first = rows.first().getByTestId("dispatch-candidate").first();
  // The recommended tiers name no candidates: each project fills them from the agents set up.
  await expect(rows.first().getByTestId("dispatch-candidate")).toHaveCount(0);
  await rows.first().getByTestId("dispatch-add-candidate").click();
  await editor.getByTestId("candidate-1-effort-low").click();
  await page.keyboard.press("Escape");
  await save.click();
  await expect(origin).toContainText("Your app-wide rules.");
  await expect(reset).toHaveText("Restore recommended tiers");

  // The project that follows them sees the change.
  await page.goBack();
  await expect(page).toHaveURL(/#\/p\/website\/dispatch$/);
  await page.reload();
  await expect(first).toHaveAttribute("aria-label", /low effort/);

  // Rules copied from another project become this project's own once saved.
  await choose(page, page.getByTestId("dispatch-copy"), "Quark MVP");
  await expect(page.getByTestId("dispatch-copied")).toContainText("Copied from Quark MVP. Save to keep them.");
  const quark = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/quark/dispatch")).json());
  await expect(rows).toHaveCount(quark.rules.length + 1);
  await save.click();
  await expect(page.getByTestId("dispatch-dirty")).toHaveCount(0);
  await expect(origin).toContainText("This project has its own rules");

  // Reset to defaults asks for a second press, then the project follows the default rules again.
  await reset.click();
  await expect(reset).toHaveText("Press again to confirm");
  await reset.click();
  await expect(origin).toContainText("This project follows the app-wide rules in Dispatch");
  await expect(rows).toHaveCount(5);

  // Restoring the recommended tiers forgets the saved defaults.
  // Dispatch is in the app menu, under Projects.
  await page.getByTestId("app-menu").click();
  await page.getByTestId("nav-defaults").click();
  await expect(page).toHaveURL(/#\/dispatch$/);
  await expect(origin).toContainText(/\d+ older projects? follows? them/);
  await reset.click();
  await reset.click();
  await expect(origin).toContainText("Quark's recommended tiers");
  await expect(rows.first().getByTestId("dispatch-candidate")).toHaveCount(0);
});

test("new project: needs at least one agent set up", async ({ page }) => {
  // No harness is signed in: the daemon would refuse the project, so the form says so first.
  await page.route("**/v1/harnesses", async (route) => {
    const response = await route.fetch();
    const list = await response.json();
    await route.fulfill({ response, json: list.map((h: any) => ({ ...h, auth: { state: "not_configured", detail: "" } })) });
  });
  await page.route("**/v1/accounts", (route) => route.fulfill({ json: [] }));
  await open(page, "#/new");
  await expect(page.getByTestId("np-no-agent")).toContainText("A project needs at least one agent");
  await page.getByPlaceholder("payments-api").fill("No agents");
  await expect(page.getByRole("button", { name: "Create project" })).toBeDisabled();
});

test("dispatch: the app-wide screen scrolls", async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 480 });
  await open(page, "#/dispatch");
  await expect(page.getByTestId("dispatch-row")).toHaveCount(5);
  const screen = page.locator(".screen").filter({ has: page.getByTestId("dispatch-editor") });
  await expect(screen).toHaveCSS("overflow-y", "auto");
  const overflows = await screen.evaluate((el) => el.scrollHeight > el.clientHeight);
  expect(overflows).toBe(true);
  await screen.evaluate((el) => el.scrollTo(0, el.scrollHeight));
  await expect(page.getByTestId("dispatch-row").last()).toBeInViewport();
});

test("dispatch: harness defaults name the model a harness starts with", async ({ page }) => {
  await open(page, "#/dispatch");
  await page.getByTestId("dispatch-tab-harnesses").click();
  const form = page.getByTestId("harness-defaults");
  await expect(form).toContainText("Claude Code");
  const save = page.getByTestId("harness-defaults-save");
  await expect(save).toBeDisabled();
  await form.getByLabel("Claude Code default model").fill("opus");
  await form.getByLabel("Claude Code default effort").selectOption("high");
  await save.click();
  await expect(save).toBeDisabled();
  const d = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/harness-defaults")).json());
  expect(d.defaults).toEqual([{ harness: "claude-code", model: "opus", effort: "high" }]);
  // The rules' own Save is the rules tab's.
  await expect(page.getByTestId("dispatch-save")).toHaveCount(0);
});

test("settings: a repo merges PRs into any branch with one switch", async ({ page }) => {
  await open(page, "#/p/website");
  await page.getByTestId("nav-settings").click();
  await page.getByTestId("settings-nav-merging").click();
  const section = page.getByTestId("setting-merge-targets");
  const repo = section.getByTestId("merge-targets-repo");
  await expect(repo).toContainText("website merges PRs into main only");
  await repo.getByRole("switch").click();
  await expect(repo).toContainText("website merges PRs into any branch");
  if (process.env.SHOTS) await section.screenshot({ path: `${process.env.SHOTS}/merge-targets.png` });
  const p = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects/website")).json());
  expect(p.merge_targets).toEqual({ any_branch: ["quark-systems/website"] });
});

test("opening a parked worker's terminal wakes it", async ({ page }) => {
  // A worker waiting in review that quarkd parked once it idled there.
  const tid: string = (await (await page.request.post("http://127.0.0.1:7392/mock/tasks/parked")).json()).id;

  const woke = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(`/v1/tasks/${encodeURIComponent(tid)}:wake`));
  await open(page, `#/t/${encodeURIComponent(tid)}`);
  await woke;
  await expect.poll(terminalText(page)).toContain("[woken: resuming the conversation]");
  await expect(page.locator(".state-note")).toHaveCount(0);
  // Off the board again, so later tests see the demo as it was.
  for (const action of ["cancel", "clear"]) await page.request.post(`http://127.0.0.1:7392/v1/tasks/${encodeURIComponent(tid)}:${action}`);
});

test("cloud account: a project picks one its owner may use, and the setting is left out where there are none", async ({ page }) => {
  await open(page, "#/");
  const proj = await page.evaluate(async () => (await fetch("http://127.0.0.1:7392/v1/projects", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ name: "Cloud account check", repos: [{ url: "git@github.com:acme/web.git" }], agent_config: { harness: "claude-code" } }),
  })).json());
  // A daemon without the route: no setting.
  await open(page, `#/p/${proj.id}/settings/connections`);
  await expect(page.getByTestId("setting-issue-tracking")).toBeVisible();
  await expect(page.getByTestId("setting-cloud-account")).toHaveCount(0);

  const accounts = [{ id: "ca_1", name: "Acme dev", account: "404040404040", provider: "aws", default_region: "us-west-2" }, { id: "ca_2", name: "Acme prod", account: "404040400077", provider: "aws", default_region: "us-east-1" }];
  let account: string | null = null;
  let region: string | null = null;
  await page.route("**/v1/projects/*/cloud-account", async (route) => {
    if (route.request().method() === "PUT") {
      const want = route.request().postDataJSON() as { account: string | null; region: string | null };
      if (want.account === "ca_2") return route.fulfill({ status: 422, json: { error: { code: "not_allowed", message: "not allowed" } } });
      account = want.account;
      region = want.region;
    }
    return route.fulfill({ json: { account, accounts, unavailable: false, region } });
  });
  await page.reload();
  const row = page.getByTestId("setting-cloud-account");
  const pick = row.getByTestId("cloud-account-pick");
  await expect(pick).toContainText("None");
  await pick.click();
  await page.getByRole("option", { name: "AWS · Acme prod (…0077)" }).click();
  await expect(row).toContainText("This project's owner may not use that account.");
  await pick.click();
  await page.getByRole("option", { name: "AWS · Acme dev (…4040)" }).click();
  await expect(pick).toContainText("AWS · Acme dev (…4040)");
  await expect(row.getByTestId("setting-changed")).toBeVisible();

  // The region defaults to the account's; the project may choose another.
  const regionPick = row.getByTestId("cloud-region-pick");
  await expect(regionPick).toContainText("Default region (us-west-2 · US West (Oregon))");
  await regionPick.click();
  await page.getByRole("option", { name: "eu-west-1 · Europe (Ireland)" }).click();
  await expect(regionPick).toContainText("eu-west-1 · Europe (Ireland)");
  expect(region).toBe("eu-west-1");
  if (process.env.SHOTS) await row.screenshot({ path: `${process.env.SHOTS}/cloud-account.png` });
});
