import { expect, test, type Page } from "@playwright/test";
import { PEOPLE_SCREENS, SCREENS } from "./screens";

// Every clickable element whose text can carry a person's name, email or
// login must carry data-person-text on itself, so clicks anywhere in it are
// marked. `unmarked` follows posthog-js: a click counts when the element or
// an ancestor is a, button, form, input, select, textarea or label, or has
// cursor: pointer, and sends the clicked element's own text plus the text
// of each such tag above it (nested spans of a and button included).
//
// Each person field gets its own made-up name, set by the field's key while
// walking the daemon's answers (empty fields are filled in), so a hit says
// which field was seen. The connection name comes from storage, as in
// analytics-people.spec.ts. A field no screen shows goes in NOT_SHOWN with
// the reason. Each test adds what it saw to the shared `seen` set (one
// worker, so it is shared) and the last test only checks the set, so a name
// that never reaches a screen cannot pass silently.
const DAEMON = "http://127.0.0.1:7392";

const FIELDS: Record<string, string> = {
  identity: "ZzIdentity@example.test",
  label: "ZzLabelPerson",
  owner: "ZzOwnerPerson",
  connection: "ZzConnectionPerson",
  started_by: "ZzStartedPerson",
  accountable: "ZzAccountablePerson",
  author_pr: "ZzPrAuthor",
  author_review: "ZzReviewAuthor",
  author_comment: "ZzCommentAuthor",
  author_artifact: "ZzArtifactAuthor",
  author_commit: "ZzCommitAuthor",
  answered_by: "ZzAnsweredBy",
  decided_by: "ZzDecidedBy",
  dispatched_by: "ZzDispatchedBy",
};
const NEEDLES = Object.values(FIELDS);
const seen = new Set<string>();

// Fields no visited screen shows, with the reason and where it was seen.
const NOT_SHOWN: Record<string, string> = {
  author_artifact: "an artifact's created_by is shown only as You or Coordinator, never as a name (app/src/artifacts.ts, makerOf)",
  decided_by: "memory proposals start undecided in the demo data; decided_by only shows after a person decides one (app/src/screens/memory/Curator.tsx)",
};


test.beforeAll(async () => {
  for (const path of ["/mock/long-text", "/mock/attribution"]) {
    const r = await fetch(`${DAEMON}${path}`, { method: "POST" });
    expect(r.ok).toBe(true);
  }
});

/** Rename the demo's people in every JSON answer, by the field's key. */
async function renamePeople(page: Page) {
  if ((page as any).__peopleRenamed) return;
  (page as any).__peopleRenamed = true;
  const state = { inFlight: 0 };
  (page as any).__peopleInFlight = state;
  await page.route("**/v1/**", async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    // Forward only the demo daemon. Any other address (the seeded 7380, a
    // 7393 with nothing on it, ...) is answered as unreachable here, never
    // fetched: a Node fetch to a real Quark on 7380 would leave the test.
    // Specific routes a test registers later (7394, 7395) run first.
    if (new URL(route.request().url()).origin !== DAEMON) {
      try { return await route.abort("connectionrefused"); } catch { return; }
    }
    state.inFlight++;
    try {
      let res;
      try {
        res = await fetch(route.request().url(), { method: "GET", headers: { accept: "application/json" } });
      } catch {
        // The daemon did not answer (or the test just ended): answer the
        // same way, and do no harm if the route is already gone.
        try { return await route.abort("connectionrefused"); } catch { return; }
      }
      const type = res.headers.get("content-type") ?? "";
      const raw = await res.text();
      if (!type.includes("json")) return route.fulfill({ status: res.status, headers: { "content-type": type }, body: raw });
      let body: unknown;
      try { body = JSON.parse(raw); } catch { return route.fulfill({ status: res.status, headers: { "content-type": type }, body: raw }); }
      const walk = (v: unknown): unknown => {
        if (Array.isArray(v)) return v.map(walk);
        if (!v || typeof v !== "object") return v;
        const out: Record<string, unknown> = {};
        for (const [k, val] of Object.entries(v as Record<string, unknown>)) out[k] = walk(val);
        if ("harness" in out && "label" in out) { out.identity = FIELDS.identity; out.label = FIELDS.label; out.owner = { user_id: "u_needle", name: FIELDS.owner }; }
        if ("user_id" in out && "name" in out && typeof out.name === "string") out.name = FIELDS.owner;
        if ("owner" in out) {
          if (out.owner && typeof out.owner === "object") {
            const o = out.owner as Record<string, unknown>;
            o.name = FIELDS.owner;
          } else out.owner = FIELDS.owner;
        }
        for (const key of ["started_by", "accountable"] as const) {
          const holder = out[key];
          if (holder && typeof holder === "object" && (holder as Record<string, unknown>).person && typeof (holder as Record<string, unknown>).person === "object") {
            const person = (holder as Record<string, unknown>).person as Record<string, unknown>;
            person.name = FIELDS[key];
            person.id = `per_${key}`;
          }
        }
        if ("author" in out) {
          if ("subject" in out) out.author = FIELDS.author_commit;
          else if ("submitted_at" in out) out.author = FIELDS.author_review;
          else if ("kind" in out || "text" in out) out.author = FIELDS.author_comment;
          else if ("state" in out && "number" in out) out.author = FIELDS.author_pr;
        }
        if ("created_by" in out && "file_name" in out) out.created_by = FIELDS.author_artifact;
        if ("answered_by" in out) out.answered_by = FIELDS.answered_by;
        if ("decided_by" in out && "decided_at" in out) out.decided_by = FIELDS.decided_by;
        if ("dispatched_by" in out) out.dispatched_by = FIELDS.dispatched_by;
        return out;
      };
      return route.fulfill({ status: res.status, headers: { "content-type": type }, json: walk(body) });
    } finally {
      state.inFlight--;
    }
  });
}

/** Seed the connection list with one named connection, from storage. */
async function seedConnection(page: Page) {
  await page.addInitScript((name: string) => {
    const w = window as any;
    if (!sessionStorage.getItem("seeded-people")) {
      sessionStorage.setItem("seeded-people", "1");
      localStorage.setItem("quark.connections", JSON.stringify([
        { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" },
        { id: "daemon:http://127.0.0.1:7393", kind: "local", name, custom_name: name, address: "http://127.0.0.1:7393", last_used: "" },
      ]));
    }
    w.__TAURI_INTERNALS__ = {
      invoke: async (cmd: string) => (cmd === "connections_list" ? JSON.parse(localStorage.getItem("quark.connections") ?? "[]") : null),
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" }, windowLabel: "main" },
    };
  }, FIELDS.connection);
}

/**
 * Wait until loading has ended: no /v1 request in flight and the page's
 * text the same on two looks in a row.
 */
async function settle(page: Page, ready: string) {
  await expect(page.locator(ready).first()).toBeVisible();
  let prev = "";
  await expect.poll(async () => {
    if (((page as any).__peopleInFlight as { inFlight: number } | undefined)?.inFlight) { prev = ""; return "busy"; }
    const text = await page.evaluate(() => document.body.innerText);
    if (text === prev) return "settled";
    prev = text;
    return "changed";
  }, { intervals: [100, 150, 200], timeout: 10_000 }).toBe("settled");
}

/** Which fields were seen anywhere on the page. */
async function seenOn(page: Page): Promise<string[]> {
  const text = await page.evaluate(() => document.body.innerText);
  return Object.entries(FIELDS).filter(([, needle]) => text.includes(needle)).map(([field]) => field);
}

async function recordSeen(page: Page) {
  for (const f of await seenOn(page)) seen.add(f);
}

/** What posthog-js 1.467 sends when each element is clicked, by its own rules. */
async function unmarked(page: Page) {
  return page.evaluate((needles: string[]) => {
    const COMPAT = ["a", "button", "form", "input", "select", "textarea", "label"];
    const tag = (e: Element) => e.tagName.toLowerCase();
    const own = (el: Element) => [...el.childNodes].filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.textContent ?? "").join("");
    const nested = (el: Element): string => [...el.children].filter((c) => tag(c) === "span").map((c) => own(c) + " " + nested(c)).join(" ");
    const sent = (el: Element) => tag(el) === "a" || tag(el) === "button" ? own(el) + " " + nested(el) : own(el);
    const pointer = (el: Element) => getComputedStyle(el).cursor === "pointer";
    const found: any[] = [];
    for (const el of document.body.querySelectorAll("*")) {
      if (el.closest("[data-person-text]") || el.closest(".ph-no-capture")) continue;
      const up: Element[] = []; for (let p = el.parentElement; p; p = p.parentElement) up.push(p);
      if (!(pointer(el) || COMPAT.includes(tag(el)) || up.some((p) => COMPAT.includes(tag(p)) || pointer(p)))) continue;
      const text = [sent(el), ...up.filter((p) => COMPAT.includes(tag(p))).map(sent)].join(" | ");
      const hit = needles.filter((n) => text.includes(n));
      if (hit.length) found.push({ tag: tag(el), hit, testid: el.closest("[data-testid]")?.getAttribute("data-testid"), text: text.slice(0, 100) });
    }
    return found;
  }, NEEDLES);
}

async function checkScreen(page: Page, name: string, hash: string, ready: string) {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}` + hash);
  await settle(page, ready);
  if (hash === "#/connections") {
    await expect(page.getByTestId("connections-row-daemon:http://127.0.0.1:7393")).toContainText(FIELDS.connection);
  }
  if (hash === "#/accounts") {
    await expect(page.getByTestId("account-owner").first()).toContainText(FIELDS.owner);
  }
  await recordSeen(page);
  expect(await unmarked(page), `unmarked person text on ${name}`).toEqual([]);
}

for (const [name, hash, ready] of [...SCREENS, ...PEOPLE_SCREENS]) {
  test(`no unmarked person text on a clickable element: ${name}`, async ({ page }) => {
    await checkScreen(page, name, hash, ready);
  });
}

test("no unmarked person text in the connection switcher menu", async ({ page }) => {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}#/`);
  await settle(page, "main");
  await page.getByTestId("connection-switcher").click();
  await expect(page.getByTestId("ui-menu")).toBeVisible();
  await expect(page.getByTestId("ui-menu")).toContainText(FIELDS.connection);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

for (const [hash, name] of [["#/accounts", "accounts"], ["#/p/longtext/settings", "settings"], ["#/p/attribution/settings", "attribution settings"]] as const) {
  test(`no unmarked person text in an open Select on ${name}`, async ({ page }) => {
    await renamePeople(page);
    await page.goto(`/?daemon=${DAEMON}` + hash);
    await settle(page, "main");
    const selects = page.getByRole("combobox");
    await expect(selects.first()).toBeVisible();
    for (let i = 0; i < await selects.count(); i++) {
      await selects.nth(i).click();
      // A Radix Select opens a listbox of role=option; a native <select> has none.
      if (await page.getByRole("listbox").count()) await expect(page.getByRole("listbox").getByRole("option").first()).toBeVisible();
      await settle(page, "main");
      await recordSeen(page);
      expect(await unmarked(page), `unmarked person text in the Select on ${hash}`).toEqual([]);
      await page.keyboard.press("Escape");
    }
  });
}

test("a memory entry with its commit open has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.goto(`/?daemon=${DAEMON}#/p/website/memory`);
  await settle(page, "main");
  await page.keyboard.press("a");
  await page.getByTestId("memory-row").first().click();
  await page.getByTestId("memory-commit").first().click();
  await expect(page.getByTestId("memory-commit-view")).toBeVisible();
  await expect(page.getByTestId("memory-commit-view")).toContainText(FIELDS.author_commit);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("one artifact open has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.goto(`/?daemon=${DAEMON}#/p/longtext/library`);
  await settle(page, "main");
  await page.getByTestId("artifact-card").first().click();
  await settle(page, "main");
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("one connection opened has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}#/connections/${encodeURIComponent("daemon:http://127.0.0.1:7393")}`);
  await settle(page, "main");
  await expect(page.getByTestId("connection-details")).toContainText(FIELDS.connection);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("signed-in devices, and the dialog ending a sign-in, have no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  const devices = [{ id: "dev_2", name: FIELDS.connection, kind: "phone", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current: false }];
  await page.route(`${DAEMON}/v1/health`, async (r) => {
    const res = await r.fetch();
    return r.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
  });
  await page.route(`${DAEMON}/v1/paired-devices**`, (r) => r.fulfill({ json: devices, headers: { "access-control-allow-origin": "*" } }));
  await page.goto(`/?daemon=${DAEMON}#/connections/${encodeURIComponent(`daemon:${DAEMON}`)}`);
  const section = page.getByTestId("signed-in-devices");
  await expect(section).toContainText(FIELDS.connection);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
  await section.getByRole("button", { name: `Sign out ${FIELDS.connection}` }).click();
  await expect(page.getByTestId("end-device")).toContainText(`Sign out ${FIELDS.connection}?`);
  expect(await unmarked(page)).toEqual([]);
});

test("a pull request with reviews and comments has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.goto(`/?daemon=${DAEMON}#/pr/pr-2`);
  await settle(page, "main");
  await expect(page.locator("body")).toContainText(FIELDS.author_review);
  await expect(page.locator("body")).toContainText(FIELDS.author_comment);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("an answered decision has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.goto(`/?daemon=${DAEMON}#/p/quark/decisions/d-3`);
  await settle(page, "main");
  await expect(page.locator("body")).toContainText(FIELDS.answered_by);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("a worker brief tab has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.goto(`/?daemon=${DAEMON}#/t/attr-signed-in-asker`);
  await settle(page, "main");
  await page.getByRole("tab", { name: "Brief" }).first().click();
  await settle(page, "main");
  await expect(page.locator("body")).toContainText(FIELDS.dispatched_by);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});


test("the launch dropdown with a connection chosen has no unmarked person text, closed or open", async ({ page }) => {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}#/connections`);
  await settle(page, "main");
  const trigger = page.getByTestId("connections-launch").getByRole("combobox");
  await expect(trigger).toBeVisible();
  await trigger.click();
  await expect(page.getByRole("option", { name: FIELDS.connection })).toBeVisible();
  await recordSeen(page);
  expect(await unmarked(page), "unmarked person text in the open launch dropdown").toEqual([]);
  await page.getByRole("option", { name: FIELDS.connection }).locator("span").first().click();
  await expect(trigger).toContainText(FIELDS.connection);
  await recordSeen(page);
  expect(await unmarked(page), "unmarked person text in the closed launch dropdown").toEqual([]);
});

test("the Move to dropdown has no unmarked person text, closed or open", async ({ page }) => {
  await renamePeople(page);
  await page.addInitScript((name: string) => {
    const cloud = (n: number) => ({ id: `cloud:https://cloud.quark.example|dp_${n}`, kind: "cloud", name, address: "https://acme.quark.example",
      control: "https://cloud.quark.example", cluster: `dp_${n}`, last_used: "2026-12-01T00:00:00Z", state: { signed_in: true, projects: 0 } });
    localStorage.setItem("quark.connections", JSON.stringify([
      { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" }, cloud(1), cloud(2),
    ]));
    (window as any).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string) => (cmd === "connections_list" ? JSON.parse(localStorage.getItem("quark.connections") ?? "[]") : null),
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" }, windowLabel: "main" },
    };
  }, FIELDS.connection);
  await page.goto(`/?daemon=${DAEMON}#/p/longtext/settings/lifecycle`);
  await settle(page, "main");
  await page.getByTestId("move-project").click();
  const trigger = page.getByTestId("move-target");
  await expect(trigger).toBeVisible();
  await trigger.click();
  await expect(page.getByRole("option", { name: FIELDS.connection }).first()).toBeVisible();
  await recordSeen(page);
  expect(await unmarked(page), "unmarked person text in the open Move to dropdown").toEqual([]);
  await page.getByRole("option", { name: FIELDS.connection }).first().locator("span").first().click();
  await expect(trigger).toContainText(FIELDS.connection);
  await recordSeen(page);
  expect(await unmarked(page), "unmarked person text in the closed Move to dropdown").toEqual([]);
});

test("the device-code dialog naming the device that signed in has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  const device = { id: "dev_new", name: FIELDS.connection, kind: "phone", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current: false };
  let pairedCalls = 0;
  await page.route(`${DAEMON}/v1/health`, async (r) => {
    const res = await r.fetch();
    return r.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
  });
  await page.route(`${DAEMON}/v1/paired-devices/codes`, (r) => r.fulfill({ json: { code: "BCDF-GHJK", qr: null, address: DAEMON }, headers: { "access-control-allow-origin": "*" } }));
  await page.route(`${DAEMON}/v1/paired-devices**`, (r) => {
    pairedCalls++;
    return r.fulfill({ json: pairedCalls <= 1 ? [] : [device], headers: { "access-control-allow-origin": "*" } });
  });
  await page.goto(`/?daemon=${DAEMON}#/connections/${encodeURIComponent(`daemon:${DAEMON}`)}`);
  await expect(page.getByTestId("signed-in-devices")).toBeVisible();
  await page.getByTestId("device-add").click();
  const dialog = page.getByTestId("device-code");
  await expect(dialog).toContainText(`${FIELDS.connection} is signed in`);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("the remove-connection dialog has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}#/connections`);
  await settle(page, "main");
  await page.getByTestId(`connections-remove-daemon:http://127.0.0.1:7393`).click();
  const dialog = page.getByTestId("remove-connection");
  await expect(dialog).toContainText(`Remove ${FIELDS.connection} from this computer?`);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("the add-connection dialog has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await seedConnection(page);
  await page.goto(`/?daemon=${DAEMON}#/connections`);
  await settle(page, "main");
  await page.getByTestId("connections-add").click();
  const dialog = page.getByTestId("add-connection");
  await expect(dialog).toBeVisible();
  await page.route("http://127.0.0.1:7394/v1/health", (r) => r.fulfill({ json: { version: "0.5.0", api_version: 1, api_min: 1 }, headers: { "access-control-allow-origin": "*" } }));
  await dialog.getByRole("radio", { name: /Another address/ }).click();
  await dialog.getByTestId("add-connection-address").fill("http://127.0.0.1:7394");
  await dialog.getByTestId("add-connection-name").fill(FIELDS.connection);
  await dialog.getByTestId("add-connection-action").click();
  await expect(dialog).toContainText(`${FIELDS.connection}: added`);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("the approve-device dialog has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.addInitScript((name: string) => {
    (window as any).__TAURI_INTERNALS__ = {
      invoke: async (cmd: string) => cmd === "remote_device_lookup" ? { device: name, expires_in: 600 } : null,
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" }, windowLabel: "main" },
    };
  }, FIELDS.connection);
  await page.goto(`/?daemon=${DAEMON}#/connections`);
  await settle(page, "main");
  await page.evaluate((control) => window.dispatchEvent(new CustomEvent("quark:device-code", { detail: { control, code: "BCDF-GHJK" } })), DAEMON);
  const dialog = page.getByTestId("approve-device");
  await expect(dialog).toContainText(`Sign in ${FIELDS.connection} as you?`);
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});
test("an edit form naming another connection has no unmarked person text", async ({ page }) => {
  await renamePeople(page);
  await page.addInitScript((name: string) => {
    localStorage.setItem("quark.connections", JSON.stringify([
      { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" },
      { id: "daemon:http://127.0.0.1:7393", kind: "local", name, custom_name: name, address: "http://127.0.0.1:7393", last_used: "" },
      { id: "daemon:http://127.0.0.1:7395", kind: "local", name: "Other", custom_name: "Other", address: "http://127.0.0.1:7395", last_used: "" }]));
    (window as any).__TAURI_INTERNALS__ = { invoke: async (cmd: string) => (cmd === "connections_list" ? JSON.parse(localStorage.getItem("quark.connections") ?? "[]") : null), transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" }, windowLabel: "main" } };
  }, FIELDS.connection);
  await page.route("http://127.0.0.1:7395/**", (r) => r.fulfill({ json: { version: "0.5.0", api_version: 1, api_min: 1 }, headers: { "access-control-allow-origin": "*" } }));
  await page.goto(`/?daemon=${DAEMON}#/connections/${encodeURIComponent("daemon:http://127.0.0.1:7395")}`);
  await settle(page, "main");
  await page.getByTestId("connection-address").fill("http://127.0.0.1:7393");
  await page.getByTestId("connection-save").click();
  await expect(page.getByText(`That is already here as ${FIELDS.connection}.`)).toBeVisible();
  await recordSeen(page);
  expect(await unmarked(page)).toEqual([]);
});

test("every person field was seen on some screen", async () => {
  if (seen.size === 0) test.skip(true, "run the whole file: this test only checks what the other tests saw");
  const unseen = Object.keys(FIELDS).filter((f) => !seen.has(f) && !(f in NOT_SHOWN));
  expect(unseen, `person fields never seen on a screen: ${unseen.join(", ")}`).toEqual([]);
});
