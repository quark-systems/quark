// Connections: the switcher at the top of the left list, the Connections screen, and the page a
// window shows when its connection doesn't answer or is signed out. The desktop shell's commands
// are stubbed where a test needs the desktop app.
import { expect, test, type Page } from "@playwright/test";

const HERE = "http://127.0.0.1:7392"; // the demo daemon
const CLOUD = "https://cloud.quark.example";
const ACME = `cloud:${CLOUD}|dp_1`;

/** Stands in for the desktop shell. `out` starts signed out of Quark Cloud. */
async function desktop(page: Page, { out = false, connections = [] as object[] } = {}) {
  await page.addInitScript(({ out, connections }) => {
    const w = window as any;
    if (!sessionStorage.getItem("seeded")) {
      sessionStorage.setItem("seeded", "1");
      localStorage.setItem("quark.connections", JSON.stringify(connections));
      localStorage.setItem("quark.moveOffer.dismissed", "");
    }
    w.calls = [];
    w.signedOut = out;
    const refuse = () => { if (w.signedOut) throw "not signed in to this Quark Cloud"; };
    const answers: Record<string, (a: any) => unknown> = {
      remote_sign_in: () => { w.signedOut = false; return { user: { login: "leo", name: "Leo Marsh" }, orgs: [] }; },
      remote_sign_out: () => { w.signedOut = true; return null; },
      remote_me: () => { refuse(); return { user: { login: "leo", name: "Leo Marsh" } }; },
      remote_data_planes: () => { refuse(); return [{
        org: { id: "org_1", name: "Acme Robotics", role: "admin" },
        data_plane: { id: "dp_1", name: "Leo's runtime", region: "us-west-2", status: "active", address: "https://acme.quark.example" },
      }]; },
      remote_token: () => { refuse(); return { token: "t", address: "https://acme.quark.example", role: "admin", expires_in: 900 }; },
      remote_org_github: () => ({ ready: true, installation: { id: 1, account: "acme-robotics" }, linkable: [] }),
      remote_device_lookup: () => ({ device: "Leo's iPad", expires_in: 500 }),
      remote_device_approve: () => ({ device: "Leo's iPad" }),
      connections_list: () => JSON.parse(localStorage.getItem("quark.connections") ?? "[]"),
    };
    w.__TAURI_INTERNALS__ = {
      invoke: async (cmd: string, args: any) => { w.calls.push([cmd, args]); return cmd in answers ? answers[cmd](args) : null; },
      transformCallback: () => 0,
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
    };
  }, { out, connections });
  await page.route("https://acme.quark.example/**", (r) => (new URL(r.request().url()).pathname === "/v1/health"
    ? r.fulfill({ json: { version: "0.6.0", api_version: 1, last_seq: 0, instance_id: "acme" }, headers: { "access-control-allow-origin": "*" } })
    : r.fulfill({ status: 404, json: { error: { code: "route_not_found" } }, headers: { "access-control-allow-origin": "*" } })));
}

const acme = { id: ACME, kind: "cloud", name: "Acme", custom_name: "Acme", own_name: "Leo's runtime", address: "https://acme.quark.example",
  control: CLOUD, cluster: "dp_1", last_used: "2026-12-01T00:00:00Z", state: { signed_in: true, projects: 2 } };
const local = { id: "local", kind: "local", name: "This Mac", address: "http://127.0.0.1:7380", last_used: "" };

const open = async (page: Page, hash = "#/") => {
  await page.goto(`/?daemon=${HERE}${hash}`);
  await expect(page.getByTestId("connection")).toHaveText("connected");
};
const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as any).calls.filter((x: any) => x[0] === c).map((x: any) => x[1]), cmd);

test("in a browser, the switcher lists the connections it has used, without windows or Quark Cloud", async ({ page }) => {
  await open(page);
  await expect(page.getByTestId("connection-switcher")).toContainText("127.0.0.1:7392");
  await page.getByTestId("connection-switcher").click();
  const menu = page.getByTestId("ui-menu");
  await expect(menu.getByTestId(`connection-daemon:${HERE}`)).toHaveAttribute("aria-checked", "true");
  await expect(menu.getByTestId(`connection-window-daemon:${HERE}`)).toHaveCount(0);
  await menu.getByTestId("connection-add").click();
  await expect(page.getByTestId("add-connection")).toBeVisible();
  await expect(page.getByTestId("add-connection")).not.toContainText("Quark Cloud");
});

test("the switcher moves the window between Quark Cloud and this computer, by menu and by key", async ({ page }) => {
  await desktop(page, { connections: [local, acme] });
  await open(page);
  const switcher = page.getByTestId("connection-switcher");
  await switcher.click();
  const menu = page.getByTestId("ui-menu");
  // This computer first, whatever was used last.
  await expect(menu.getByRole("menuitemradio").first()).toContainText("This computer");
  await expect(menu.getByTestId(`connection-${ACME}`)).toContainText("Quark Cloud");
  await menu.getByTestId(`connection-window-${ACME}`).click();
  expect(await calls(page, "open_window")).toEqual([{ connection: ACME }]);
  await expect(switcher).toContainText("127.0.0.1:7392");

  await switcher.click();
  await menu.getByTestId(`connection-${ACME}`).click();
  await expect(switcher).toContainText("Acme");
  // This computer, the third connection's demo daemon, and back: the way home always works.
  const mod = await page.evaluate(() => (/Mac/.test(navigator.platform) ? "Meta" : "Control"));
  await page.keyboard.press(`${mod}+3`);
  await expect(switcher).toContainText("127.0.0.1:7392");
  await expect(page.getByTestId("connection")).toHaveText("connected");
  await page.keyboard.press(`${mod}+1`);
  await expect(switcher).toContainText("This computer");
});

test("adding Quark Cloud signs in, keeps the window where it is, and offers to switch", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await desktop(page, { out: true });
  await open(page, "#/connections/add");
  const dialog = page.getByTestId("add-connection");
  await dialog.getByTestId("add-connection-address").fill(CLOUD);
  await dialog.getByTestId("add-connection-name").fill("Acme");
  await dialog.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(dialog).toContainText("Acme: signed in and added");
  await expect(dialog).toContainText("This window is still on 127.0.0.1:7392");
  await dialog.getByRole("button", { name: "Stay here" }).click();
  await expect(page.getByTestId("connection")).toHaveText("connected");
  await expect(page.getByTestId(`connections-row-${ACME}`)).toContainText("Acme");
  // The projects here can now move there.
  await expect(page.getByTestId("move-offer")).toBeVisible();
  expect(errors).toEqual([]);
});

/** A Quark that lets in only devices that signed in with BCDF-GHJK, at `origin`. */
async function askingForCodes(page: Page, origin: string, signedIn: (headers: Record<string, string>) => boolean) {
  const cors = { "access-control-allow-origin": "*", "access-control-allow-headers": "*" };
  await page.route(`${origin}/v1/**`, (r) => {
    if (r.request().method() === "OPTIONS") return r.fulfill({ status: 204, headers: cors });
    if (!signedIn(r.request().headers())) return r.fulfill({ status: 401, json: { error: { code: "pairing_required", message: "pair it" } }, headers: cors });
    return new URL(r.request().url()).pathname === "/v1/health"
      ? r.fulfill({ json: { status: "ok", version: "0.6.0", api_version: 1, last_seq: 0, instance_id: "box" }, headers: cors })
      : r.fulfill({ status: 404, json: { error: { code: "route_not_found" } }, headers: cors });
  });
}

test("a page a Quark serves asks this browser for a code, and opens once it is right", async ({ page }) => {
  const origin = "http://127.0.0.1:1421";
  let paired: any = null;
  await askingForCodes(page, origin, () => !!paired);
  await page.route(`${origin}/v1/paired-devices/pair`, (r) => {
    const body = r.request().postDataJSON();
    if (body.code !== "bcdfghjk") return r.fulfill({ status: 400, json: { error: { code: "wrong_code", message: "that code doesn't work" } } });
    paired = body;
    return r.fulfill({ status: 201, json: { device: { id: "dev_1" } } });
  });
  await page.route(`${origin}/`, async (r) => {
    const res = await r.fetch();
    return r.fulfill({ response: res, body: (await res.text()).replace("<head>", '<head><meta name="quark-hosted" content="1">') });
  });
  await page.goto("/");
  const ask = page.getByTestId("enter-code");
  await expect(ask).toContainText("Sign in to 127.0.0.1:1421");
  await expect(ask).toContainText("quarkd pair");
  await expect(ask.getByTestId("pair-submit")).toBeDisabled();
  await ask.getByTestId("pair-code").fill("XXXX-XXXX");
  await ask.getByTestId("pair-submit").click();
  await expect(ask).toContainText("That code doesn't work. It may have been used");
  await expect(page.getByTestId("auth-expired-banner")).toHaveCount(0);
  await ask.getByTestId("pair-code").fill("bcdfghjk");
  await ask.getByTestId("pair-submit").click();
  await expect(ask).toHaveCount(0);
  expect(paired).toMatchObject({ kind: "browser" });
  expect(paired.name).toMatch(/^Chrome on /);
});

/** Keeps sign-ins with a code as the desktop shell does. */
async function keepingSignIns(page: Page) {
  await page.addInitScript(() => {
    const w = window as any;
    const invoke = w.__TAURI_INTERNALS__.invoke;
    w.__TAURI_INTERNALS__.invoke = async (cmd: string, args: any) => {
      const known = await invoke(cmd, args);
      const key = `token ${args?.address}`;
      if (cmd === "pairing_token") return localStorage.getItem(key);
      if (cmd === "pairing_sign_out") { localStorage.removeItem(key); return null; }
      if (cmd !== "pairing_pair") return known;
      if (args.code !== "BCDF-GHJK") throw "That code doesn't work.";
      localStorage.setItem(key, "qkd_1");
      return "qkd_1";
    };
  });
}

const BOX = "http://127.0.0.1:7394";
const box = { id: `daemon:${BOX}`, kind: "local", name: "Workshop", custom_name: "Workshop", address: BOX, last_used: "" };

/** Drops the kept sign-in before any page code can read it: init scripts run on
 *  every load, ahead of the app, so a token set by a previous pass never reaches
 *  `pairing_token` and no still-open page can write it back. Sign-ins made from
 *  the UI do not reload the page, so they survive until the next load. */
async function dropBoxTokenOnLoad(page: Page) {
  await page.addInitScript((key) => localStorage.removeItem(key), `token ${BOX}`);
}

test("a window already open when its Quark starts asking for codes signs in from the bar, on any screen", async ({ page }) => {
  await desktop(page, { connections: [local, box] });
  await keepingSignIns(page);
  await dropBoxTokenOnLoad(page);
  // It let everyone in until now.
  let asks = false;
  const seen: (string | undefined)[] = [];
  await askingForCodes(page, BOX, (h) => { seen.push(h.authorization); return !asks || h.authorization === "Bearer qkd_1"; });
  for (const from of ["#/", "#/connections"]) {
    asks = false;
    await page.goto("about:blank");
    // Only now, with the old page gone, start recording: a poll from it
    // could otherwise land in this pass and carry its cached token.
    seen.length = 0;
    await page.goto(`/?daemon=${BOX}${from}`);
    // It has loaded; its event stream is not part of the stand-in.
    await expect(page.getByTestId("connection-switcher")).toContainText("Reconnecting");
    // The kept token was gone before this page could read it: this pass's
    // requests to the stand-in carried no authorization at all.
    expect(seen.length).toBeGreaterThan(0);
    expect(seen.every((h) => !h)).toBe(true);
    asks = true;
    const bar = page.getByTestId("auth-expired-banner");
    await expect(bar).toContainText("signed out", { timeout: 20_000 });
    await bar.getByTestId("sign-in-again").click();
    const ask = page.getByTestId("enter-code");
    await ask.getByTestId("pair-code").fill("BCDF-GHJK");
    await ask.getByTestId("pair-submit").click();
    await expect(ask).toHaveCount(0);
    await expect(bar).toHaveCount(0);
  }
});

test("a connection's details take the code its Quark asks for", async ({ page }) => {
  await desktop(page, { connections: [local, box] });
  await keepingSignIns(page);
  await dropBoxTokenOnLoad(page);
  await askingForCodes(page, BOX, (h) => h.authorization === "Bearer qkd_1");
  // From another connection, and from the one that is signed out.
  for (const at of [HERE, BOX]) {
    await page.goto("about:blank");
    await page.goto(`/?daemon=${at}#/connections`);
    const row = page.getByTestId(`connections-row-${box.id}`);
    if (at === BOX) await row.getByRole("button", { name: "Sign in to Workshop" }).click();
    else await row.getByRole("link").click();
    const status = page.getByTestId("connection-status");
    await expect(status).toContainText("It asks this computer to sign in with a code");
    await status.getByTestId("pair-code").fill("BCDF-GHJK");
    await status.getByTestId("pair-submit").click();
    await expect(status).toContainText("Quark answers at this address");
    await expect(status.getByTestId("pair-code")).toHaveCount(0);
    // The next pass starts signed out again: dropBoxTokenOnLoad drops the kept
    // token before the next page can read it, so no removal is needed here.
  }
});

test("a Quark behind a sign-in the app can't give says so and leads back", async ({ page }) => {
  await desktop(page, { connections: [local, box] });
  const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "*" };
  await page.route(`${BOX}/v1/**`, (r) => r.fulfill({ status: r.request().method() === "OPTIONS" ? 204 : 401, body: "", headers }));
  await page.goto(`/?daemon=${BOX}#/`);
  const down = page.getByTestId("connection-down");
  await expect(down).toContainText("Workshop refused this device");
  await expect(down.getByTestId("connection-retry")).toBeVisible();
  await expect(down.getByTestId("sign-in-again")).toHaveCount(0);
  await expect(down.getByTestId("connection-back")).toBeVisible();
});

test("the desktop app signs in with a code when adding an address, and again when it was signed out", async ({ page }) => {
  await desktop(page, { connections: [local] });
  await keepingSignIns(page);
  let ended = false;
  await askingForCodes(page, BOX, (h) => !ended && h.authorization === "Bearer qkd_1");
  await open(page, "#/connections/add");
  const dialog = page.getByTestId("add-connection");
  await dialog.getByText("Another address").click();
  await dialog.getByTestId("add-connection-address").fill(BOX);
  await dialog.getByRole("button", { name: "Check and add" }).click();
  const add = dialog.getByRole("button", { name: "Sign in and add" });
  await expect(add).toBeDisabled();
  await dialog.getByTestId("pair-code").fill("BCDF-GHJX");
  await add.click();
  await expect(dialog).toContainText("That code doesn't work.");
  await dialog.getByTestId("pair-code").fill("BCDF-GHJK");
  await add.click();
  await expect(dialog).toContainText("127.0.0.1:7394: added");
  ended = true;
  await dialog.getByRole("button", { name: "Switch now" }).click();
  const ask = page.getByTestId("enter-code");
  await expect(ask).toContainText("Sign in to 127.0.0.1:7394");
  ended = false;
  await ask.getByTestId("pair-code").fill("BCDF-GHJK");
  await ask.getByTestId("pair-submit").click();
  await expect(ask).toHaveCount(0);
  // Removing the connection ends its sign-in.
  await page.goto("/#/connections");
  await page.getByTestId(`connections-remove-daemon:${BOX}`).click();
  await page.getByTestId("remove-connection").getByRole("button", { name: "Remove from this computer" }).click();
  await expect.poll(() => calls(page, "pairing_sign_out")).toEqual([{ address: BOX }]);
});

test("a signed-in device lets in another with a code, sees it arrive, and signs it out", async ({ page }) => {
  const cors = { "access-control-allow-origin": "*", "access-control-allow-methods": "*", "access-control-allow-headers": "*" };
  const mac = { id: "dev_1", name: "Quark app on studio", kind: "desktop", paired_at: "2026-12-01T00:00:00Z", last_seen_at: "2026-12-01T00:00:00Z", current: true };
  let devices: object[] = [mac];
  await page.route(`${HERE}/v1/health`, async (r) => {
    const res = await r.fetch();
    return r.fulfill({ response: res, json: { ...await res.json(), capabilities: { pairing: true } } });
  });
  await page.route(`${HERE}/v1/paired-devices**`, (r) => r.fulfill({ json: devices, headers: cors }));
  await page.route(`${HERE}/v1/paired-devices/**`, (r) => {
    if (r.request().method() === "DELETE") { devices = [mac]; return r.fulfill({ status: 204, headers: cors }); }
    if (r.request().method() === "OPTIONS") return r.fulfill({ status: 204, headers: cors });
    return r.fulfill({ status: 201, headers: cors, json: { code: "BCDF-GHJK", expires_at: "2026-12-01T00:10:00Z", address: "https://box.tail1.ts.net",
      link: "quark://pair?x", qr: { size: 21, path: "M0 0h7v1h-7z" } } });
  });
  await open(page, `#/connections/${encodeURIComponent(`daemon:${HERE}`)}`);
  const section = page.getByTestId("signed-in-devices");
  await expect(section).toContainText("This device");
  await section.getByTestId("device-add").click();
  const dialog = page.getByTestId("device-code");
  await expect(dialog.getByTestId("device-code-value")).toHaveText("BCDF-GHJK");
  await expect(dialog.getByTestId("device-qr")).toBeVisible();
  devices = [{ ...mac, id: "dev_2", name: "Leo's iPhone", kind: "phone", current: false }, mac];
  await expect(dialog).toContainText("Leo's iPhone is signed in");
  await dialog.getByRole("button", { name: "Done" }).click();
  await section.getByRole("button", { name: "Sign out Leo's iPhone" }).click();
  await page.getByTestId("end-device").getByRole("button", { name: "Sign out", exact: true }).click();
  await expect(section.getByTestId("device-dev_2")).toHaveCount(0);
});

test("a scanned link fills in the address and the code, and sends nothing by itself", async ({ page }) => {
  await desktop(page, { connections: [local] });
  await open(page);
  await page.evaluate(() => window.dispatchEvent(new CustomEvent("quark:pair-code", { detail: { address: "https://box.tail1.ts.net", code: "BCDF-GHJK" } })));
  const dialog = page.getByTestId("add-connection");
  await expect(dialog.getByTestId("add-connection-address")).toHaveValue("https://box.tail1.ts.net");
  await expect(dialog.getByTestId("pair-code")).toHaveValue("BCDF-GHJK");
  await expect(dialog.getByRole("button", { name: "Sign in and add" })).toBeEnabled();
  expect(await calls(page, "pairing_pair")).toEqual([]);
});

test("adding another address checks it first", async ({ page }) => {
  await page.route("http://127.0.0.1:7391/**", (r) => r.abort());
  await page.route("http://127.0.0.1:7393/v1/health", (r) => r.fulfill({ json: { version: "0.6.0", api_version: 1 }, headers: { "access-control-allow-origin": "*" } }));
  await open(page, "#/connections/add");
  const dialog = page.getByTestId("add-connection");
  const address = dialog.getByTestId("add-connection-address");
  const add = dialog.getByRole("button", { name: "Check and add" });
  await address.fill("http://quark.example.com");
  await add.click();
  await expect(dialog).toContainText("Use https://");
  await address.fill(HERE);
  await add.click();
  await expect(dialog).toContainText("already here");
  await address.fill("127.0.0.1:7391");
  await add.click();
  await expect(dialog).toContainText("Nothing answered at http://127.0.0.1:7391");
  await address.fill("127.0.0.1:7393");
  await dialog.getByTestId("add-connection-name").fill("Dev build");
  await add.click();
  await expect(dialog).toContainText("Dev build: added");
  await dialog.getByRole("button", { name: "Stay here" }).click();
  await expect(page.getByTestId("connections-row-daemon:http://127.0.0.1:7393")).toContainText("Dev build");
});

test("a connection's details rename it, check it, sign it out and in, and remove it", async ({ page }) => {
  await desktop(page, { connections: [local, acme] });
  await open(page, "#/connections");
  await page.getByTestId(`connections-row-${ACME}`).getByRole("link").click();
  const details = page.getByTestId("connection-details");
  await expect(details.getByTestId("connection-status")).toContainText("Quark 0.6.0 works with this app");
  await expect(details.getByTestId("connection-cloud")).toContainText("Signed in as leo");
  await expect(details.getByTestId("github-Acme Robotics")).toContainText("linked to acme-robotics");
  await expect(details.getByTestId("connection-address")).toHaveAttribute("readonly", "");

  await details.getByTestId("connection-name").fill("Acme team");
  await details.getByTestId("connection-save").click();
  await expect(page.getByTestId(`connections-row-${ACME}`)).toContainText("Acme team");

  await details.getByTestId("connection-sign-out").click();
  await expect(details.getByTestId("connection-status")).toContainText("Signed out");
  // Signing out of Quark Cloud leaves the window's own connection alone.
  await expect(page.getByTestId("connection")).toHaveText("connected");
  await details.getByTestId("connection-sign-in").click();
  await expect(details.getByTestId("connection-cloud")).toContainText("Signed in as leo");

  await details.getByTestId("connection-remove").click();
  await page.getByTestId("remove-connection-keep").click();
  await expect(details).toBeVisible();
  await details.getByTestId("connection-remove").click();
  await page.getByTestId("remove-connection-action").click();
  await expect(page.getByTestId(`connections-row-${ACME}`)).toHaveCount(0);
  // Its sign-in goes with it: nothing else uses it.
  expect(await calls(page, "remote_sign_out")).toHaveLength(2);

  await page.getByTestId("connections-row-local").getByRole("link").click();
  await expect(details).toContainText("can't be removed");
  await expect(details.getByTestId("connection-remove")).toHaveCount(0);
});

test("a connection is removed from its row, and the window goes to this computer when it showed it", async ({ page }) => {
  await desktop(page, { connections: [local, acme] });
  await open(page, "#/connections");
  const demo = page.getByTestId(`connections-row-daemon:${HERE}`);
  await demo.getByRole("button", { name: "Remove 127.0.0.1:7392" }).click();
  await page.getByTestId("remove-connection-action").click();
  await expect(demo).toHaveCount(0);
  await expect(page.getByTestId("connections-row-local")).toContainText("In this window");
  await expect(page.getByTestId("connections-row-local").getByRole("button", { name: /^Remove/ })).toHaveCount(0);
  await expect(page.getByTestId(`connections-row-${ACME}`).getByRole("button", { name: "Remove Acme" })).toBeVisible();
});

test("a device sign-in link opens its approve step", async ({ page }) => {
  await desktop(page, { connections: [local, acme] });
  await open(page);
  await page.evaluate((control) => window.dispatchEvent(new CustomEvent("quark:device-code", { detail: { control, code: "BCDF-GHJK" } })), CLOUD);
  const dialog = page.getByTestId("approve-device");
  await expect(dialog).toContainText("Sign in Leo's iPad as you?");
  await dialog.getByRole("button", { name: "Approve" }).click();
  await expect(dialog).toContainText("Signed in Leo's iPad");
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(dialog).toHaveCount(0);
});

test("a connection that doesn't answer says so and leads back", async ({ page }) => {
  await desktop(page, { connections: [local, { id: "daemon:http://127.0.0.1:7391", kind: "local", name: "Dev build", custom_name: "Dev build", address: "http://127.0.0.1:7391", last_used: "" }] });
  await page.route("http://127.0.0.1:7391/**", (r) => r.abort());
  await page.goto("/?daemon=http://127.0.0.1:7391#/");
  const down = page.getByTestId("connection-down");
  await expect(down).toContainText("Can't reach Dev build");
  await expect(down).toContainText("127.0.0.1:7391");
  // It keeps trying underneath without the page coming and going.
  await page.waitForTimeout(1500);
  await expect(down).toBeVisible();
  await expect(page.getByTestId("dock")).toHaveCount(0);
  await down.getByRole("button", { name: "Edit connection" }).click();
  await expect(page.getByTestId("connection-details")).toContainText("Nothing answered");
  await page.goBack();
  await down.getByTestId("connection-back").click();
  await expect(page.getByTestId("connection-switcher")).toContainText("This computer");
});

test("signed out of Quark Cloud, the window offers to sign in or go back", async ({ page }) => {
  await desktop(page, { out: true, connections: [local, { ...acme, state: { signed_in: false } }] });
  await open(page);
  await page.getByTestId("connection-switcher").click();
  await expect(page.getByTestId("ui-menu").getByTestId(`connection-${ACME}`)).toContainText("Signed out");
  await page.getByTestId("ui-menu").getByTestId(`connection-${ACME}`).click();
  const down = page.getByTestId("connection-down");
  await expect(down).toContainText("Signed out of Acme");
  await expect(down.getByTestId("connection-back")).toContainText("Switch to This computer");
  await down.getByTestId("sign-in-again").click();
  await expect(down).toHaveCount(0);
});
