// A Quark Cloud and one runtime behind it, made up, for the UI tests: enough of
// crates/quark-control and quarkd's /v1 to sign in, read Projects, answer, chat and sleep.
//   node ios/scripts/stub.mjs [port]
// The same Quark answers under /direct, as one at its own address does: it signs a device in
// with the code BCDF-GHJK. /stub/sleep puts it to sleep; /stub/sign-out ends that device's sign-in.
// Every request must carry its token in a header; one in a URL is refused.
import { createHash } from "node:crypto";
import http from "node:http";

const port = Number(process.argv[2] ?? 7399);
const ago = (min) => new Date(Date.now() - min * 60_000).toISOString();
const base = `http://localhost:${port}`;

const projects = [
  { id: "prj_atlas", name: "Atlas Lead", icon: "layers", icon_color: "yellow" },
  { id: "prj_search", name: "Search", icon: "bolt", icon_color: "yellow", parent_id: "prj_atlas" },
  { id: "prj_orchard", name: "Orchard", icon: "leaf", icon_color: "green" },
  { id: "prj_widget", name: "Widget", icon: "phone", icon_color: "violet" },
].map((p) => ({ status: "ready", repos: [], created_at: ago(9000), updated_at: ago(60), ...p }));

let seq = 100;
let awake = true;
let waking = 0;
let paired = 0;
const own = () => `Bearer qkd_stub${paired}`;
let signedIn = false;
const sockets = new Set();
const answers = new Map();
const decisions = [
  {
    id: "dec_1", number: 12, project_id: "prj_atlas", state: "open", opened_at: ago(12),
    question: "Index personal notes in the first release, or only shared pages?",
    brief: {
      team: "prj_search",
      context: "The index is ready for **shared pages** today. Notes hold private text, so they need the privacy review first.",
      options: [{ label: "Wait for notes", consequence: "The release moves by about 2 days." }, { label: "Shared only", consequence: "Ships today; notes follow." }],
      recommended: "Shared only", recommended_why: "Nobody has asked for notes yet, and the review is already booked.",
      evidence: [{ label: "Privacy review checklist", url: "https://example.com/review" }],
    },
  },
  {
    id: "dec_2", number: 4, project_id: "prj_orchard", state: "open", opened_at: ago(3),
    question: "Keep the old import format readable for one more release?",
    brief: { options: [{ label: "Yes, one more" }, { label: "Drop it now" }] },
  },
];
const branches = { tsk_1: "quark/calendar", tsk_2: "quark/sort" };
const task = (id, project_id, title, state, tone, state_note) =>
  ({ id, branch: branches[id], project_id, title, state, tone, state_note, harness: "claude-code", created_at: ago(90), updated_at: ago(2) });
const tasks = [
  task("tsk_1", "prj_orchard", "Read the harvest calendar from the new API", "running", "busy", "running the tests"),
  task("tsk_2", "prj_orchard", "Sort varieties by ripening week", "in_review", "ready", "PR is green"),
  task("tsk_3", "prj_widget", "Draw the small widget", "failed", "failed", "the build stopped"),
  task("tsk_5", "prj_widget", "Cache the widget's pictures", "in_review", "ready", "the PR is open"),
  task("tsk_4", "prj_search", "Index shared pages", "running", "busy", "writing the index"),
];
const pr = {
  id: "pr_1", project_id: "prj_widget", task_id: "tsk_5", url: "https://example.com/acme/widget/pull/31", repo: "acme/widget", number: 31,
  title: "Keep the widget's pictures on the device", state: "open", base_ref: "main", mergeable: "mergeable", checks_state: "failing",
  checks: [
    { name: "ci / lint", status: "success", conclusion: "success", details_url: "https://example.com/run/1" },
    { name: "ci / test", status: "failure", conclusion: "timed_out", details_url: "https://example.com/run/2" },
  ],
};
const say = (role, text, more = {}) => ({ id: ++seq, role, text, is_error: false, truncated: false, ts: ago(5), ...more });
const step = (title) => say("tool_call", "{}", { tool_name: "Bash", tool: { kind: "shell", title } });
const talks = {
  "coordinators:prj_orchard": [
    say("user", "Plan the harvest calendar. Write the plan down so the workers can follow it."),
    step("Read the repository"),
    say("assistant", "Let me check what the old calendar did first."),
    say("tool_call", JSON.stringify({ title: "Read the harvest calendar from the new API", brief: "…" }), { tool_name: "mcp__quark-coordinator__start_task", tool_call_id: "c1", tool: { kind: "other", title: "start_task" } }),
    say("tool_result", "Started calendar on claude-code sonnet at high effort.", { tool_call_id: "c1" }),
    say("tool_call", "{}", { tool_name: "mcp__quark-coordinator__publish_artifact", tool_call_id: "c2", tool: { kind: "other", title: "publish_artifact" } }),
    say("tool_result", 'Published doc "Harvest plan" as harvest-plan version 2 (art_1, library/harvest-plan/plan.md).', { tool_call_id: "c2" }),
    say("tool_call", JSON.stringify({ question: "Keep the old import format readable for one more release?", options: ["Yes, one more", "Drop it now"] }), { tool_name: "mcp__quark-coordinator__ask_user", tool_call_id: "c3", tool: { kind: "other", title: "ask_user" } }),
    say("tool_result", "Asked the user (decision 4). Their answer wakes you.", { tool_call_id: "c3" }),
    say("assistant", "The plan is in the library and the first worker is on it."),
    say("user", "[JOB NOTIFICATION]\n\n<notification status=\"completed\" exitCode=\"0\" ranFor=\"1m06s\" description=\"Load the sample harvest\">\n<result>\nOutput:\n240 rows\n\nExit Code: 0\n</result>\n</notification>"),
    say("user", "Engine note: Project memory: a new memory was added to the Project's Beads as `weeks`. The entry:\n\n  Harvest weeks start on Monday."),
    say("user", "Wake prj_orchard#7: 2 items need your judgment. Act through your tools and end your turn when nothing more needs you.\n- [done] sort: done: sorted by week.\n- [decision] calendar: asks: v1 or v2 of the API?"),
    step("Read the two updates"),
    say("assistant", "Sorting is done. I told the calendar worker to use v2."),
    say("user", "Where are we with the harvest calendar?"),
    step("Check the workers"), step("Read the pull request"),
    say("assistant", "Two things are moving:\n\n- The calendar now reads from the **new API**. Its tests are running.\n- Sorting by ripening week is ready to merge.\n\n```\n14 passed, 0 failed\n```\n\nI need one answer from you about the old import format."),
  ],
  "tasks:tsk_1": [
    say("user", "Read the harvest calendar from the new API."),
    say("thinking", "The old client caches weeks by number."), step("Read calendar.ts"), step("Run the tests"),
    say("assistant", "The calendar reads weeks from the new API. I am running the whole suite now."),
  ],
};
const activity = [
  ["decision_opened", { kind: "coordinator" }, "Asked: keep the old import format readable for one more release?", "needs_you", 3, "prj_orchard", [{ kind: "decision", id: "dec_2", label: "D-4" }]],
  ["pr_opened", { kind: "worker", name: "Sort varieties by ripening week", task_id: "tsk_2" }, "Opened a pull request", "ok", 9, "prj_orchard", []],
  ["task_failed", { kind: "worker", name: "Draw the small widget", task_id: "tsk_3" }, "Stopped: the build failed", "failed", 40, "prj_widget", []],
  ["message", { kind: "person", name: "Sam" }, "Where are we with the harvest calendar?", "info", 55, "prj_orchard", []],
].map(([kind, actor, text, status, min, project_id, refs], i) => ({ seq: 90 - i, at: ago(min), project_id, kind, actor, text, status, refs }));

const counts = () => ({ busy: 0, needs_you: 0, ready: 0, failed: 0, parked: 0, idle: 0 });
function statusView() {
  const open = decisions.filter((d) => d.state === "open");
  const attention = [
    ...tasks.filter((t) => t.state === "failed").map((t) => ({ key: `worker:${t.id}`, kind: "worker", target_id: t.id, title: t.title, project_id: t.project_id, since: ago(40) })),
    ...(pr.checks_state === "failing" ? [{ key: `pr:${pr.id}`, kind: "pull_request", target_id: pr.id, title: pr.title, project_id: pr.project_id, since: ago(20) }] : []),
    ...open.map((d) => ({ key: `decision:${d.id}`, kind: "decision", target_id: d.id, title: d.question, project_id: d.project_id, since: d.opened_at })),
  ].map((a) => ({ ...a, project_name: projects.find((p) => p.id === a.project_id).name }));
  const rows = projects.map((p) => {
    const mine = tasks.filter((t) => t.project_id === p.id);
    const c = counts();
    for (const t of mine) c[t.tone]++;
    c.needs_you += open.filter((d) => d.project_id === p.id).length;
    return {
      id: p.id, name: p.name, status: "ready", attention: 0, open_decisions: 0, open_pull_requests: 0, failing_pull_requests: 0,
      counts: c, last_activity: ago(p.id === "prj_widget" ? 40 : 3),
      workers: mine.map((t) => ({ id: t.id, title: t.title, state: t.state, tone: t.tone, note: t.state_note, harness: t.harness, updated_at: t.updated_at })),
    };
  });
  return { attention, counts: counts(), projects: rows };
}

function emit(type, project_id, payload) {
  const b = Buffer.from(JSON.stringify({ seq: ++seq, project_id, type, ts: new Date().toISOString(), payload }));
  const head = b.length < 126 ? Buffer.from([0x81, b.length]) : Buffer.from([0x81, 126, b.length >> 8, b.length & 255]);
  for (const s of sockets) s.write(Buffer.concat([head, b]));
}

const read = async (req) => {
  let s = "";
  for await (const c of req) s += c;
  return s ? JSON.parse(s) : {};
};
const send = (res, status, body, headers = {}) => {
  res.writeHead(status, { "content-type": "application/json", ...headers });
  res.end(body === undefined ? "" : JSON.stringify(body));
};
const refuse = (res, status, code, message, headers) => send(res, status, { error: { code, message } }, headers);

async function cloud(req, res, path) {
  const session = { refresh_token: "stub-refresh", access_token: "stub-session", expires_in: 900 };
  if (path === "/v1/auth/token") {
    const b = await read(req);
    return b.code === "test" && b.code_verifier?.length === 43 ? send(res, 200, session) : refuse(res, 400, "bad_code", "no such code");
  }
  if (path === "/v1/auth/refresh") return send(res, 200, session);
  if (path === "/v1/auth/logout") return send(res, 204);
  if (req.headers.authorization !== "Bearer stub-session") return refuse(res, 401, "unauthorized", "sign in");
  if (path === "/v1/me") return send(res, 200, { user: { id: "usr_1", name: "Sam", login: "sam" }, orgs: [{ id: "org_1", name: "Acme", role: "admin" }] });
  if (path === "/v1/me/devices") return send(res, 200, { id: "dev_1", notifications: true });
  if (path === "/v1/orgs/org_1/data-planes") return send(res, 200, { data_planes: [{ id: "dp_1", name: "sam", status: "active", address: `${base}/dp/dp_1`, created_by: "usr_1" }] });
  if (path === "/v1/orgs/org_1/projects") {
    const doing = { prj_atlas: "needs_you", prj_orchard: awake ? "working" : "needs_you" };
    return send(res, 200, { projects: projects.map((p) => ({ id: p.id, name: p.name, status: "ready", activity: doing[p.id] ?? "idle", last_active: ago(20), runtime: "dp_1" })) });
  }
  if (path === "/v1/tokens") return send(res, 200, { token: "stub-runtime", address: `${base}/dp/dp_1`, role: "admin", expires_in: 900 });
  refuse(res, 404, "not_found", "no such path");
}

async function runtime(req, res, path, query, direct) {
  if (direct && path === "/v1/paired-devices/pair") {
    const { code, name, kind } = await read(req);
    if (code !== "BCDF-GHJK" || !name || !["phone", "tablet"].includes(kind)) return refuse(res, 400, "wrong_code", "that code doesn't work");
    paired += 1;
    signedIn = true;
    return send(res, 201, { device: { id: `pd_${paired}`, name, kind }, token: `qkd_stub${paired}` });
  }
  if (direct && !(signedIn && req.headers.authorization === own())) return refuse(res, 401, paired ? "device_signed_out" : "pairing_required", "sign in with a code");
  if (direct && path === "/v1/paired-devices/current") {
    signedIn = false;
    return send(res, 204);
  }
  if (!direct && req.headers.authorization !== "Bearer stub-runtime") return refuse(res, 401, "unauthorized", "a token is required");
  if (path === "/_gateway/active") return send(res, 204);
  if (!awake) {
    if (req.headers["x-quark-wake"] !== "1") return refuse(res, 503, "asleep", "Quark is asleep.", { "x-quark-workspace-asleep": "1" });
    waking ||= Date.now();
    if (Date.now() - waking < 4000) return refuse(res, 503, "waking", "Quark is waking up.", { "retry-after": "3" });
    awake = true;
    waking = 0;
  }
  if (path === "/v1/health") {
    return send(res, 200, { status: "ok", version: "0.6.0", api_version: 1, api_min: 1, engine: "native", last_seq: seq, instance_id: "stub", features: ["compat", "idempotency_key"] });
  }
  if (path === "/v1/projects") return send(res, 200, projects);
  if (path === "/v1/status") return send(res, 200, statusView());
  if (path === "/v1/decisions") {
    const of = query.get("project_id");
    return send(res, 200, decisions.filter((d) => (of ? d.project_id === of : d.state === "open")));
  }
  if (path === "/v1/projects/prj_orchard/artifacts/harvest-plan") {
    return send(res, 200, { id: "art_1", project_id: "prj_orchard", slug: "harvest-plan", title: "Harvest plan", kind: "doc", current_version: 2, file_name: "plan.md", mime: "text/markdown", bytes: 90 });
  }
  if (path === "/v1/projects/prj_orchard/artifacts/harvest-plan/versions/2/content") {
    res.writeHead(200, { "content-type": "text/markdown" });
    return res.end("# Steps\n\n- Read weeks from the new API\n- Sort varieties by ripening week\n\nBoth ship together.");
  }
  if (path === "/v1/activity") return send(res, 200, { entries: activity, head: seq, more: false });
  let m;
  if ((m = /^\/v1\/decisions\/(\w+)(:answer)?$/.exec(path))) {
    const d = decisions.find((x) => x.id === m[1]);
    if (!d) return refuse(res, 404, "not_found", "no such decision");
    if (!m[2]) return send(res, 200, d);
    const key = req.headers["idempotency-key"];
    const b = await read(req);
    if (answers.has(key)) return send(res, 200, answers.get(key), { "idempotent-replayed": "true" });
    if (d.state !== "open") return refuse(res, 409, "already_answered", "This was already answered.");
    Object.assign(d, { state: "answered", answer: b.answer, answered_by: b.answered_by });
    answers.set(key, d);
    send(res, 200, d);
    return emit("decision.answered", d.project_id, { id: d.id });
  }
  if ((m = /^\/v1\/projects\/(\w+)\/tasks$/.exec(path))) return send(res, 200, tasks.filter((t) => t.project_id === m[1]));
  if ((m = /^\/v1\/projects\/(\w+)\/activity$/.exec(path))) return send(res, 200, { entries: activity.filter((a) => a.project_id === m[1]), head: seq, more: false });
  if (path === "/v1/pull-requests/pr_1") return send(res, 200, pr);
  if ((m = /^\/v1\/tasks\/(\w+):relaunch$/.exec(path))) {
    const t = tasks.find((x) => x.id === m[1]);
    Object.assign(t, { state: "running", tone: "busy", state_note: "building again" });
    send(res, 204);
    return emit("task.updated", t.project_id, { task_id: t.id });
  }
  if ((m = /^\/v1\/tasks\/(\w+)$/.exec(path))) {
    const t = tasks.find((x) => x.id === m[1]);
    return t ? send(res, 200, t) : refuse(res, 404, "not_found", "no such task");
  }
  if (/^\/v1\/coordinators\/\w+\/outbox$/.test(path)) return send(res, 200, []);
  if ((m = /^\/v1\/(coordinators|tasks)\/(\w+)\/(messages|transcript)$/.exec(path))) {
    const [, kind, id] = m;
    const talk = (talks[`${kind}:${id}`] ??= []);
    if (req.method === "GET") return send(res, 200, talk.filter((i) => i.id > Number(query.get("after") ?? 0)));
    const { text } = await read(req);
    const isChat = kind === "coordinators";
    const project = isChat ? id : tasks.find((t) => t.id === id).project_id;
    const add = (role, words) => {
      const item = say(role, words);
      item.id = seq + 1; // the event that carries it
      talk.push(item);
      emit(isChat ? "coordinator.message" : "worker.transcript", project, isChat ? { coordinator_id: id } : { task_id: id });
    };
    if (isChat) send(res, 202, { coordinator_id: id, confirmed: true, accepted_at: ago(0), message_id: "msg_1", state: "sent" });
    else send(res, 204);
    add("user", text);
    // Its worker pushes a fix, and the checks run again.
    if (id === pr.task_id && text.includes("ci / test: timed out")) {
      pr.checks_state = "pending";
      Object.assign(pr.checks[1], { status: "pending", conclusion: null });
      emit("pr.updated", project, { id: pr.id });
    }
    setTimeout(() => add("assistant", "On it. I will tell you when it is done."), 700);
    return;
  }
  refuse(res, 404, "not_found", "no such path");
}

const server = http.createServer((req, res) => {
  const u = new URL(req.url, base);
  if (/token|bearer/i.test(u.search)) return refuse(res, 400, "secret_in_url", "a token was sent in a URL");
  if (u.pathname === "/stub/sleep") {
    awake = false;
    for (const s of sockets) s.destroy();
    return send(res, 204);
  }
  if (u.pathname === "/stub/sign-out") {
    signedIn = false;
    for (const s of sockets) s.destroy();
    return send(res, 204);
  }
  const m = /^\/(dp\/dp_1|direct)(\/.*)$/.exec(u.pathname);
  (m ? runtime(req, res, m[2], u.searchParams, m[1] === "direct") : cloud(req, res, u.pathname)).catch((e) => refuse(res, 500, "stub", String(e)));
});
server.on("upgrade", (req, socket) => {
  const direct = req.url.startsWith("/direct/");
  if (!awake || req.headers.authorization !== (direct ? own() : "Bearer stub-runtime") || (direct && !signedIn)) return socket.destroy();
  const accept = createHash("sha1").update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  sockets.add(socket);
  socket.on("close", () => sockets.delete(socket));
  socket.on("error", () => {});
  socket.on("data", () => {});
});
server.listen(port, () => console.log(`stub Quark Cloud on ${base}`));
