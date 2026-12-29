// The small fake of Quark Cloud's API shared by the deleting browser tests.
import type { Page, Route } from "@playwright/test";

const LONG = "An extraordinarily long name that a person or an agent wrote without a thought for the width of any box it lands in";

interface Opts {
  attempts?: number;
  /** What DELETE /data-planes/<id> answers. */
  deleteStatus?: number;
  deleteCode?: string | null;
  /** What DELETE /orgs/<id> answers. */
  orgDeleteStatus?: number;
  /** What POST .../remove answers. */
  removeStatus?: number;
  removeCode?: string | null;
  deploymentAdmin?: boolean;
  longNames?: boolean;
  /** Both runtimes belong to Matt (the person looking). */
  samePerson?: boolean;
  /** Turn console telemetry on, pointing at this host with this key. */
  telemetry?: { host: string; key: string };
}

export interface Controls {
  deleteStatus: number;
  deleteCode: string | null;
  /** The org's deletion finished in the background: `me()` lists only org_2 and org_1 answers 404. */
  orgGone: boolean;
  /** Statuses the next org-scoped requests answer with, one each, then normal answers resume. */
  failNext: number[];
  /** The third and later `me()` answers list no org_1 (the person was removed;
   *  StrictMode fires Console's own load twice, so those two still see it). */
  dropMeAfterFirst: boolean;
  /** The runtime route answers 404: the runtime does not exist. */
  runtimeGone: boolean;
  /** Delay before a runtimeGone 404 answers, in real milliseconds. */
  runtimeDelayMs: number;
  /** The members request always answers 403 (the person is no longer a member). */
  forbidMembers: boolean;
  /** The runtimes list answers empty while the org still exists (its last
   *  runtime marked deleted, the org not yet removed). */
  emptyRuntimes: boolean;
}

export async function fake(page: Page, opts: Opts = {}): Promise<Controls> {
  const attempts = opts.attempts ?? 0;
  const controls: Controls = { deleteStatus: opts.deleteStatus ?? 204, deleteCode: opts.deleteCode ?? null, orgGone: false, failNext: [], dropMeAfterFirst: false, runtimeGone: false, runtimeDelayMs: 0, forbidMembers: false, emptyRuntimes: false };
  let meCalls = 0;
  const state = { gone: new Set<string>(), deleting: new Set<string>(), orgDeleting: false, revived: new Set<string>() };
  const user = { id: "u1", name: opts.longNames ? LONG : "Matt", login: "matt", avatar_url: null };
  const priya = { id: "u2", name: "Priya Shah", login: "priya", avatar_url: null };
  const orgName = opts.longNames ? LONG : "Apptio";
  const cluster = (id: string, status: string, by: string, over: Record<string, unknown> = {}) => ({
    id, name: `${id} runtime`, region: "cluster", status, address: null, version: "0.5.0",
    nodes: null, last_seen: new Date(Date.now() - 60_000).toISOString(), created_at: "2026-12-01T00:00:00Z", created_by: by,
    org_deleting: state.orgDeleting, delete_attempts: attempts, last_delete_attempt_at: new Date(Date.now() - 25 * 60_000).toISOString(), ...over,
  });
  const err = (status: number, code: string | null, message: string) =>
    ({ status, json: { error: { code, message } } });
  await page.route((u) => u.port === "1421" && (u.pathname.startsWith("/v1/") || u.pathname.startsWith("/console/") || u.pathname.startsWith("/dp/")), async (r: Route) => {
    const { pathname } = new URL(r.request().url());
    if (pathname.startsWith("/dp/")) return r.fulfill({ status: 200, contentType: "text/html", body: "<html></html>" });
    if (pathname.startsWith("/console/")) return r.fulfill({ response: await r.fetch({ url: "http://127.0.0.1:1421/console.html" }) });
    const method = r.request().method();
    if (pathname === "/v1/auth/web/session") return r.fulfill({ json: { access_token: "t", expires_in: 900, token_type: "Bearer" } });
    if (pathname === "/v1/me") {
      meCalls += 1;
      const gone = controls.orgGone || (controls.dropMeAfterFirst && meCalls > 2);
      return r.fulfill({ json: { user, orgs: gone
        ? controls.orgGone ? [{ id: "org_2", name: "Other", slug: "other", role: "admin", owner: true }] : []
        : [{ id: "org_1", name: orgName, slug: "apptio", role: "admin", owner: true }], deployment_admin: opts.deploymentAdmin ?? true } });
    }
    if (pathname.startsWith("/v1/orgs/org_2/")) {
      // The org the person lands in once org_1 is gone: enough for Home to load empty.
      if (pathname === "/v1/orgs/org_2/projects" || pathname === "/v1/orgs/org_2/data-planes") return r.fulfill({ json: pathname.endsWith("projects") ? { projects: [] } : { data_planes: [] } });
      return r.fulfill(err(404, "not_found", "not in this test"));
    }
    if (pathname.startsWith("/v1/orgs/org_1/")) {
      if (controls.orgGone) return r.fulfill(err(404, "not_found", "no such org"));
      const fail = controls.failNext.shift();
      if (fail) return r.fulfill(err(fail, "boom", `Quark Cloud answered ${fail}`));
    }
    if (pathname === "/v1/orgs/org_1/data-planes") {
      if (controls.emptyRuntimes) return r.fulfill({ json: { data_planes: [] } });
      const rows = [
        ...(state.gone.has("dp_old") ? [] : [cluster("dp_old", "deleting", "u1")]),
        ...(state.gone.has("dp_new") ? [] : [cluster("dp_new", state.deleting.has("dp_new") ? "deleting" : "active", opts.samePerson ? "u1" : "u2")]),
      ];
      return r.fulfill({ json: { data_planes: rows } });
    }
    if (pathname === "/v1/orgs/org_1/members") return controls.forbidMembers ? r.fulfill(err(403, "forbidden", "not a member")) : r.fulfill({ json: { members: [{ user, role: "admin", owner: true }, { user: priya, role: "member" }] } });
    if (pathname === "/v1/orgs/org_1/projects") return r.fulfill({ json: { projects: [
      { id: "p_del", name: "Deleting project", status: "ready", repos: 1, updated_at: "2026-12-20T10:00:00Z", runtime: "dp_old", owner: user, activity: "idle" },
      { id: "p_new", name: "New project", status: "ready", repos: 1, updated_at: "2026-12-20T10:00:00Z", runtime: "dp_new", owner: opts.samePerson ? user : priya, activity: "idle" },
    ] } });
    if (pathname === "/v1/orgs/org_1/fleet") return r.fulfill({ json: { reachable: true, clusters: { dp_new: { state: "running", worker_hosts: [] } }, capacity: { max_awake: 3, awake: 1 } } });
    if (pathname === "/v1/orgs/org_1/usage") return r.fulfill({ json: { from: "2026-12-01T00:00:00Z", to: "2026-12-31T00:00:00Z", clusters: {} } });
    if (pathname === "/v1/orgs/org_1/telemetry") return r.fulfill({ json: opts.telemetry
      ? { enabled: true, key: opts.telemetry.key, host: opts.telemetry.host, policy: { default: "content", floor: "off", max: "content", set_by: null, set_at: null }, me: { chosen: null, level: "content", agreed: null, agreed_at: null, notice_due: false, agreement_required: false } }
      : { enabled: false, policy: { default: "off", floor: "off", max: "off", set_by: null, set_at: null }, me: { chosen: null, level: "off", agreed: null, agreed_at: null, notice_due: false, agreement_required: false } } });
    if (pathname === "/v1/orgs/org_1/summary") return r.fulfill({ json: { admins: [user] } });
    if (pathname === "/v1/orgs/org_1/invitations") return r.fulfill({ json: { invitations: [] } });
    if (pathname === "/v1/me/agents") return r.fulfill({ json: { ready: true, agents: [{ kind: "claude", hint: "…wxyz", since: "2026-12-18T22:00:00Z", method: "subscription", state: "ok", projects: 2 }] } });
    if (pathname === "/v1/orgs/org_1/setup") return r.fulfill({ json: { github_connected: true, agents_chosen: true, invited: true, invite_skipped: false, projects: 2 } });
    if (pathname === "/v1/orgs/org_1/github") return r.fulfill({ json: { ready: true, install_url: null, installation: { id: 1, account: "Apptio", kind: "Organization", account_kind: "organization", repositories: 1, installed_by: user, installed_at: "2026-12-01T00:00:00Z", manage_url: "https://github.com" }, linkable: [] } });
    if (pathname === "/v1/orgs/org_1/agent-policies") return r.fulfill({ json: { policies: [{ harness: "claude-code", allowed: true, subscription: true, api_key: false }] } });
    if (pathname === "/v1/releases") return r.fulfill({ json: { current: null, releases: [] } });
    if (pathname === "/v1/orgs/org_1/updates") return r.fulfill({ json: { mode: "manual", day: 0, hour: 0, window_hours: 1, available: false, set_by: null, set_at: null } });
    if (pathname === "/v1/instance/alarms") return r.fulfill({ json: { alarms: [], repaired: [], alarm_counts: { needs: 0, busy: 0, warn: 0, done: 0 } } });
    if (pathname === "/v1/instance/fleet") {
      const rt = (id: string, status: string, owner: typeof user, over: Record<string, unknown> = {}) => ({
        id, status: state.revived.has(id) ? "active" : status, delete_attempts: attempts, last_delete_attempt_at: new Date(Date.now() - 25 * 60_000).toISOString(),
        state: status === "deleting" && !state.revived.has(id) ? null : "running", owner, version: "2026.12.20.1", last_seen: new Date(Date.now() - 60_000).toISOString(),
        wake_error: null, wake_error_since: null, memory_bytes: null, nodes: [], worker_hosts: null, projects: [], ...over,
      });
      const runtimes = [
        ...(state.gone.has("dp_old") ? [] : [rt("dp_old", "deleting", user)]),
        ...(state.gone.has("dp_new") ? [] : [rt("dp_new", "active", opts.samePerson ? user : priya)]),
      ];
      return r.fulfill({ json: {
        host: "h", at: "2026-12-20T10:00:00Z", metrics: { ok: true, problem: null, problems: [] }, cluster_reachable: true,
        totals: { orgs: 1, people: 2, runtimes: runtimes.length, runtimes_awake: 1, projects: 2, worker_hosts: 0, worker_hosts_awake: 0, nodes: 0, nodes_ready: 0, memory: null, cpu: null, disk: null, workers: null, unschedulable: 0 },
        orgs: [{ id: "org_1", name: orgName, slug: "apptio", people: 2, created_at: "2026-12-01T00:00:00Z", memory_bytes: 0, runtimes }],
        nodes: [], alarms: [], repaired: [], alarm_counts: { needs: 0, busy: 0, warn: 0, done: 0 }, thresholds: { warn: 80, crit: 90 },
      } });
    }
    if (pathname === "/v1/instance/runtimes/dp_old" && controls.runtimeGone) {
      if (controls.runtimeDelayMs) await new Promise((r) => setTimeout(r, controls.runtimeDelayMs));
      return r.fulfill(err(404, "not_found", "no such runtime"));
    }
    if (pathname === "/v1/instance/runtimes/dp_old") return r.fulfill({ json: {
      // The runtime's own route sends no delete_attempts or last_delete_attempt_at (runtime_map.rs).
      id: "dp_old", status: "deleting",
      state: null, node: null, owner: user, org: { id: "org_1", name: orgName }, version: "2026.12.20.1", last_seen: "2026-12-20T10:00:00Z",
      wake_error: null, core: null, projects: [{ id: "p_del", name: "Deleting project", activity: "idle", last_active: null }],
      worker_hosts: [], workers: [], workers_total: 0, workers_running: 0, reported_at: null, at: "2026-12-20T10:00:00Z",
    } });
    const del = /^\/v1\/orgs\/org_1\/data-planes\/([^/]+)$/.exec(pathname);
    if (del && method === "DELETE") {
      const status = controls.deleteStatus;
      if (status === 502) { state.deleting.add(del[1]); return r.fulfill(err(502, "delete_unfinished", "deletion has begun")); }
      if (status === 404) return r.fulfill(err(404, "not_found", "gone"));
      if (status !== 204) return r.fulfill(err(status, controls.deleteCode, "Quark Cloud answered " + status));
      state.gone.add(del[1]);
      return r.fulfill({ status: 204 });
    }
    if (pathname === "/v1/orgs/org_1" && method === "DELETE") {
      const status = opts.orgDeleteStatus ?? 502;
      if (status === 502) { state.orgDeleting = true; return r.fulfill(err(502, "delete_unfinished", "some runtimes are left")); }
      return r.fulfill({ status: 204 });
    }
    const rem = /^\/v1\/orgs\/org_1\/data-planes\/([^/]+)\/remove$/.exec(pathname);
    if (rem && method === "POST") {
      const status = opts.removeStatus ?? 204;
      if (status !== 204) {
        if (opts.removeCode === "not_deleting" || status === 404) state.revived.add(rem[1]);
        return r.fulfill(err(status, opts.removeCode ?? null, "refused"));
      }
      state.gone.add(rem[1]);
      return r.fulfill({ status: 204 });
    }
    return r.fulfill(err(404, "not_found", "not in this test"));
  });
  return controls;
}
