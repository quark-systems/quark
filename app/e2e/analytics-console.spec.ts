import { expect, test, type Page, type Route } from "@playwright/test";
import { eventCount, startFakePostHog, waitForEvent, type FakePostHog } from "./fakePostHog";

/** Present as a real browser, so posthog-js's bot filter does not drop events. */
async function presentAsRealBrowser(page: Page) {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "webdriver", { get: () => false });
    Object.defineProperty(navigator, "userAgentData", {
      get: () => ({
        brands: [{ brand: "Google Chrome", version: "140" }, { brand: "Chromium", version: "140" }, { brand: "Not-A.Brand", version: "24" }],
        mobile: false, platform: "Linux",
        getHighEntropyValues: async () => ({ architecture: "", bitness: 64, mobile: false, model: "", platform: "Linux", platformVersion: "", uaFullVersion: "140.0.0.0", wow64: false }),
      }),
    });
  });
}

// The Quark Cloud console at `content`: a click on a row naming a person
// arrives with its allowed attributes and no element text, in both element
// forms. The console is served from the app's own server with a small fake
// of Quark Cloud's API, pointed at the fake PostHog host.
const PERSON = "Zoe Example";
test.use({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36" });

let fake: FakePostHog;
test.afterEach(async () => { await fake.close(); });

async function consoleFake(page: Page, fake: FakePostHog) {
  await presentAsRealBrowser(page);
  await page.route("**/*posthog.com/**", (route) => route.abort());
  // PostHog from the vite origin to the fake host on another loopback port is
  // blocked as private-network access, so forward its paths same-origin.
  await page.route((u) => u.port === "1421" && ["/array/", "/flags/", "/e/", "/s/", "/decide/"].some((p) => u.pathname.startsWith(p)), async (r) => {
    const u = new URL(r.request().url());
    const res = await fetch(`${fake.url}${u.pathname}${u.search}`, { method: r.request().method(), body: r.request().method() === "GET" ? undefined : r.request().postDataBuffer() });
    return r.fulfill({ status: res.status, headers: { "content-type": res.headers.get("content-type") ?? "application/json" }, body: Buffer.from(await res.arrayBuffer()) });
  });
  const user = { id: "u1", name: "Matt", login: "matt", avatar_url: null };
  const person = { id: "u2", name: PERSON, login: "zoe-example", avatar_url: null };
  const cluster = (id: string, by: string) => ({
    id, name: `${id} runtime`, region: "cluster", status: "active", address: null, version: "0.5.0",
    nodes: null, last_seen: new Date(Date.now() - 60_000).toISOString(), created_at: "2026-12-01T00:00:00Z", created_by: by,
    org_deleting: false, delete_attempts: 0, last_delete_attempt_at: null,
  });
  await page.route((u) => u.port === "1421" && (u.pathname.startsWith("/v1/") || u.pathname.startsWith("/console/")), async (r: Route) => {
    const { pathname } = new URL(r.request().url());
    if (pathname.startsWith("/console/")) return r.fulfill({ response: await r.fetch({ url: "http://127.0.0.1:1421/console.html" }) });
    if (pathname === "/v1/auth/web/session") return r.fulfill({ json: { access_token: "t", expires_in: 900, token_type: "Bearer" } });
    if (pathname === "/v1/me") return r.fulfill({ json: { user, orgs: [{ id: "org_1", name: "Apptio", slug: "apptio", role: "admin", owner: true }], deployment_admin: true } });
    if (pathname === "/v1/orgs/org_1/data-planes") return r.fulfill({ json: { data_planes: [cluster("dp_1", "u2"), cluster("dp_2", "u1")] } });
    if (pathname === "/v1/orgs/org_1/members") return r.fulfill({ json: { members: [{ user, role: "admin", owner: true }, { user: person, role: "member" }] } });
    if (pathname === "/v1/orgs/org_1/projects") return r.fulfill({ json: { projects: [
      { id: "p1", name: "Example project", status: "ready", repos: 1, updated_at: "2026-12-20T10:00:00Z", runtime: "dp_1", owner: person, activity: "idle" },
    ] } });
    if (pathname === "/v1/orgs/org_1/fleet") return r.fulfill({ json: { reachable: true, clusters: {}, capacity: { max_awake: 3, awake: 1 } } });
    if (pathname === "/v1/orgs/org_1/usage") return r.fulfill({ json: { from: "2026-12-01T00:00:00Z", to: "2026-12-31T00:00:00Z", clusters: {} } });
    if (pathname === "/v1/orgs/org_1/telemetry") return r.fulfill({ json: {
      enabled: true, key: "phc_test_key", host: "http://127.0.0.1:1421",
      policy: { default: "content", floor: "off", max: "content", set_by: null, set_at: null },
      me: { chosen: null, level: "content", agreed: null, agreed_at: null, notice_due: false, agreement_required: false },
    } });
    if (pathname === "/v1/orgs/org_1/summary") return r.fulfill({ json: { admins: [user] } });
    if (pathname === "/v1/orgs/org_1/invitations") return r.fulfill({ json: { invitations: [] } });
    if (pathname === "/v1/orgs/org_1/setup") return r.fulfill({ json: { github_connected: true, agents_chosen: true, invited: true, invite_skipped: false, projects: 1 } });
    if (pathname === "/v1/orgs/org_1/github") return r.fulfill({ json: { ready: true, install_url: null, installation: { id: 1, account: "Apptio", kind: "Organization", account_kind: "organization", repositories: 1, installed_by: user, installed_at: "2026-12-01T00:00:00Z", manage_url: "https://github.com" }, linkable: [] } });
    if (pathname === "/v1/orgs/org_1/agent-policies") return r.fulfill({ json: { policies: [{ harness: "claude-code", allowed: true, subscription: true, api_key: false }] } });
    if (pathname === "/v1/releases") return r.fulfill({ json: { current: null, releases: [] } });
    if (pathname === "/v1/orgs/org_1/updates") return r.fulfill({ json: { mode: "manual", day: 0, hour: 0, window_hours: 1, available: false, set_by: null, set_at: null } });
    if (pathname === "/v1/instance/alarms") return r.fulfill({ json: { alarms: [], repaired: [], alarm_counts: { needs: 0, busy: 0, warn: 0, done: 0 } } });
    return r.fulfill({ status: 404, json: { error: { code: "route_not_found", message: pathname } } });
  });
}

for (const chainOnly of [false, true]) {
  test(`console click on a person row sends no text at content${chainOnly ? ", chain only" : ""}`, async ({ page }) => {
    fake = await startFakePostHog({ elementsChainAsString: chainOnly });
    await consoleFake(page, fake);
    await page.goto("/console/usage?org=org_1");
    const row = page.getByTestId("usage-row").filter({ hasText: PERSON });
    await expect(row).toBeVisible();
    await waitForEvent(fake, "$pageview");
    const before = eventCount(fake, "$autocapture");
    await row.getByTestId("usage-open").click();
    await waitForEvent(fake, "$autocapture", before + 1);
    const text = fake.allText();
    expect(text).not.toContain(PERSON);
    expect(text).not.toContain("zoe-example");
    // The click arrived with its allowed attributes, in whichever form.
    if (chainOnly) expect(text).toContain('attr__type=\\"button\\"');
    else expect(text).toContain('"attr__type":"button"');
  });
}
