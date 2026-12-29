// Quark's OpenCode plugin, loaded the way OpenCode loads it (a folder with a
// `server.ts`) with a stand-in for OpenCode's plugin context and for quarkd.
// The event shapes are OpenCode 2.6.7's. Run: node --test (Node 22.18+).
import assert from "node:assert/strict";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { pathToFileURL } from "node:url";

const SOURCE = new URL("../src/opencode_worker.ts", import.meta.url);
const cleanups = [];
afterEach(async () => {
  for (const f of cleanups.splice(0).reverse()) await f();
});

async function until(what, check) {
  for (let i = 0; i < 400; i++) {
    if (check()) return;
    await new Promise((r) => setTimeout(r, 10));
  }
  assert.fail(`timed out waiting for ${what}`);
}

/** The plugin running in a fake OpenCode whose Quark server has `status`. */
async function start({ status = { status: "connected" }, answer = () => 200, failGet = 0, noHook = false, hook = null, form = null, breakAfter = null, throwAfter = null, formList = [] } = {}) {
  const calls = [];
  const quarkd = createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const call = { name: req.url.split("/").pop(), key: req.headers["idempotency-key"], method: req.method, url: req.url, body: body ? JSON.parse(body) : undefined };
      calls.push(call);
      if (hook) return hook(call, res);
      res.writeHead(answer(calls.length)).end("{}");
    });
  });
  await new Promise((r) => quarkd.listen(0, "127.0.0.1", r));
  cleanups.push(() => new Promise((r) => (quarkd.closeAllConnections(), quarkd.close(r))));
  const dir = mkdtempSync(join(tmpdir(), "quark-opencode-"));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  copyFileSync(SOURCE, join(dir, "server.ts"));
  if (noHook) delete process.env.QUARK_HOOK_URL;
  else process.env.QUARK_HOOK_URL = `http://127.0.0.1:${quarkd.address().port}/hooks/t1/g1`;
  process.env.OPENCODE_CONFIG_CONTENT = "{}";
  const { default: plugin } = await import(pathToFileURL(join(dir, "server.ts")).href);

  const queue = [];
  let wake = () => {};
  let closed = false;
  let breaks = 0;
  async function* subscribe({ types }) {
    let delivered = 0;
    while (!closed) {
      while (queue.length) {
        const e = queue.shift();
        if (types.includes(e.type)) {
          if (breakAfter !== null && delivered >= breakAfter && breaks < 1) {
            breaks++;
            return;
          }
          if (throwAfter !== null && delivered >= throwAfter && breaks < 1) {
            breaks++;
            throw new Error("stream broke");
          }
          delivered++;
          yield e;
        }
      }
      await new Promise((r) => (wake = r));
    }
  }
  const hooks = { tool: [], context: [], permission: [] };
  const unload = await plugin.setup({
    options: { variable: "OPENCODE_CONFIG_CONTENT" },
    event: { subscribe },
    session: {
      get: async ({ sessionID }) => {
        if (failGet > 0) {
          failGet--;
          throw new Error("session lookup failed");
        }
        return {
          id: sessionID,
          parentID:
            sessionID === "ses_child" ? "ses_main" : sessionID === "ses_grandchild" ? "ses_child" : undefined,
        };
      },
      hook: async (name, fn) => {
        if (name === "context") hooks.context.push(fn);
        return { dispose: async () => {} };
      },
      form: form ?? {
        list: async () => ({ data: formList }),
        reply: async () => {},
        cancel: async () => {},
      },
    },
    tool: {
      hook: async (name, fn) => {
        if (name === "execute.before") hooks.tool.push(fn);
        return { dispose: async () => {} };
      },
    },
    permission: {
      hook: async (name, fn) => {
        if (name === "evaluate") hooks.permission.push(fn);
        return { dispose: async () => {} };
      },
      reply: async () => {},
    },
    mcp: { list: async () => ({ data: [{ name: "theirs", status: { status: "failed" } }, { name: "quark", status }] }) },
  });
  const stop = async () => {
    closed = true;
    const stopping = unload?.();
    wake();
    await stopping;
  };
  cleanups.push(stop);
  const emit = (type, data = {}, sessionID = "ses_main") => {
    queue.push({ type: `session.${type}`, data: { sessionID, ...data } });
    wake();
  };
  const message = (inboxID) => {
    emit("inbox.enqueued", { inboxID, item: { type: "user" } });
  };
  const turns = () => calls.map((c) => c.name).filter((n) => n !== "ready");
  const formAsked = (form, sessionID) => {
    queue.push({ type: "form.created", data: { sessionID, form: { sessionID, ...form } } });
    wake();
  };
  const emitRaw = (type, data) => { queue.push({ type, data }); wake(); };
  return { calls, dir, emit, emitRaw, message, turns, hooks, formAsked, stop };
}

test("a turn is busy from its start to its end, however it ends", async () => {
  const oc = await start();
  for (const end of ["succeeded", "failed", "interrupted"]) {
    oc.message(end);
    oc.emit("execution.started");
    oc.emit("inbox.delivered", { inboxID: end });
    oc.emit(`execution.${end}`);
  }
  await until("three turns", () => oc.turns().length >= 6);
  assert.deepEqual(oc.turns(), ["busy", "turn_end", "busy", "turn_end", "busy", "turn_end"]);
});

test("a message read in the middle of a turn is signalled once", async () => {
  const oc = await start();
  oc.message("brief");
  oc.emit("execution.started");
  oc.emit("inbox.delivered", { inboxID: "brief" });
  oc.message("steer");
  oc.emit("inbox.delivered", { inboxID: "steer" });
  // OpenCode's own notes to the agent are nobody's message.
  oc.emit("inbox.enqueued", { inboxID: "note", item: { type: "synthetic" } });
  oc.emit("inbox.delivered", { inboxID: "note" });
  oc.emit("execution.succeeded");
  await until("the turn's end", () => oc.turns().includes("turn_end"));
  assert.deepEqual(oc.turns(), ["busy", "busy", "turn_end"]);
});

test("a subagent's end is not the worker's", async () => {
  const oc = await start();
  oc.emit("execution.started");
  oc.emit("execution.started", {}, "ses_child");
  oc.emit("execution.succeeded", {}, "ses_child");
  oc.emit("execution.succeeded");
  await until("the turn's end", () => oc.turns().includes("turn_end"));
  assert.deepEqual(oc.turns(), ["busy", "turn_end"]);
});

test("a signal quarkd could not record is sent again under the same key", async () => {
  const oc = await start({ status: { status: "failed" }, answer: (n) => (n === 1 ? 503 : 200) });
  oc.emit("execution.started");
  oc.emit("execution.succeeded");
  await until("the turn's end", () => oc.turns().includes("turn_end"));
  assert.deepEqual(oc.turns(), ["busy", "busy", "turn_end"]);
  assert.equal(oc.calls[0].key, oc.calls[1].key);
  assert.notEqual(oc.calls[1].key, oc.calls[2].key);
});

// `quark_fresh` is on no list anywhere: every `quark_*` tool but recall
// is closed, whatever its name.
const CLOSED = ["report", "ask", "learned", "pull_request", "artifact", "artifacts", "read_artifact", "resolve_comment", "done", "fresh"];

test("a subagent's context has no Quark tools but recall, the main session keeps all", async () => {
  const oc = await start();
  assert.equal(oc.hooks.context.length, 1, "the context hook is registered");
  const tools = () =>
    Object.fromEntries([...CLOSED, "recall"].map((t) => [`quark_${t}`, { description: t, input: {} }]));
  const child = { sessionID: "ses_child", tools: tools() };
  await oc.hooks.context[0](child);
  assert.deepEqual(Object.keys(child.tools), ["quark_recall"]);
  const grandchild = { sessionID: "ses_grandchild", tools: tools() };
  await oc.hooks.context[0](grandchild);
  assert.deepEqual(Object.keys(grandchild.tools), ["quark_recall"]);
  const main = { sessionID: "ses_main", tools: tools() };
  await oc.hooks.context[0](main);
  assert.equal(Object.keys(main.tools).length, CLOSED.length + 1);
});

test("a subagent's permission to a closed Quark tool is denied, the main session's is not", async () => {
  const oc = await start();
  assert.equal(oc.hooks.permission.length, 1, "the permission hook is registered");
  for (const tool of CLOSED) {
    const child = { sessionID: "ses_child", action: `quark_${tool}`, effect: "allow" };
    await oc.hooks.permission[0](child);
    assert.equal(child.effect, "deny", tool);
    assert.match(child.message ?? "", /Return.*result.*started/i);
    const main = { sessionID: "ses_main", action: `quark_${tool}`, effect: "allow" };
    await oc.hooks.permission[0](main);
    assert.equal(main.effect, "allow", tool);
  }
  const recall = { sessionID: "ses_child", action: "quark_recall", effect: "allow" };
  await oc.hooks.permission[0](recall);
  assert.equal(recall.effect, "allow");
});

test("a subagent calling a closed Quark tool is refused before it runs", async () => {
  const oc = await start();
  assert.equal(oc.hooks.tool.length, 1, "the tool hook is registered");
  for (const tool of CLOSED) {
    await assert.rejects(() => oc.hooks.tool[0]({ sessionID: "ses_child", tool: `quark_${tool}`, input: {} }), /Return.*result.*started/i);
    await oc.hooks.tool[0]({ sessionID: "ses_main", tool: `quark_${tool}`, input: {} });
  }
  await oc.hooks.tool[0]({ sessionID: "ses_child", tool: "quark_recall", input: {} });
  await oc.hooks.tool[0]({ sessionID: "ses_child", tool: "read", input: {} });
});

test("without a hook address the guards still register, and nothing is signalled", async () => {
  const oc = await start({ noHook: true });
  assert.equal(oc.hooks.context.length, 1, "the context hook is registered");
  assert.equal(oc.hooks.permission.length, 1, "the permission hook is registered");
  assert.equal(oc.hooks.tool.length, 1, "the tool hook is registered");
  const child = { sessionID: "ses_child", tools: { quark_done: {}, quark_recall: {} } };
  await oc.hooks.context[0](child);
  assert.deepEqual(Object.keys(child.tools), ["quark_recall"]);
  await assert.rejects(() => oc.hooks.tool[0]({ sessionID: "ses_child", tool: "quark_done", input: {} }), /Return.*result.*started/i);
  await oc.hooks.tool[0]({ sessionID: "ses_main", tool: "quark_done", input: {} });
  oc.emit("execution.started");
  oc.emit("execution.succeeded");
  await new Promise((r) => setTimeout(r, 200));
  assert.deepEqual(oc.calls, [], "no hook address, so no turn signal or ready");
});

test("a foreign tool called done, ask or report stays open to a subagent", async () => {
  const oc = await start();
  const child = { sessionID: "ses_child", tools: { done: {}, ask: {}, report: {}, quark_done: {}, quark_recall: {} } };
  await oc.hooks.context[0](child);
  assert.deepEqual(Object.keys(child.tools).sort(), ["ask", "done", "quark_recall", "report"]);
  for (const name of ["done", "ask", "report"]) {
    const ev = { sessionID: "ses_child", action: name, effect: "allow" };
    await oc.hooks.permission[0](ev);
    assert.equal(ev.effect, "allow", name);
    await oc.hooks.tool[0]({ sessionID: "ses_child", tool: name, input: {} });
  }
});

test("a lookup that fails once is asked again and still refuses a subagent", async () => {
  const oc = await start({ failGet: 1 });
  const child = { sessionID: "ses_child", tools: { quark_done: {}, quark_recall: {} } };
  await oc.hooks.context[0](child);
  assert.deepEqual(Object.keys(child.tools), ["quark_recall"]);
  await assert.rejects(() => oc.hooks.tool[0]({ sessionID: "ses_child", tool: "quark_done", input: {} }), /started you/);
});

test("a lookup that keeps failing refuses, saying Quark could not tell", async () => {
  const oc = await start({ failGet: 99 });
  await assert.rejects(
    () => oc.hooks.tool[0]({ sessionID: "ses_child", tool: "quark_done", input: {} }),
    /could not tell.*main session may call it again/s,
  );
  const child = { sessionID: "ses_child", tools: { quark_done: {}, quark_recall: {} } };
  await oc.hooks.context[0](child);
  assert.deepEqual(Object.keys(child.tools), ["quark_recall"]);
  const ev = { sessionID: "ses_child", action: "quark_done", effect: "allow" };
  await oc.hooks.permission[0](ev);
  assert.equal(ev.effect, "deny");
  assert.match(ev.message, /could not tell/);
});

test("it is ready once OpenCode has Quark's tools", async () => {
  const oc = await start();
  await until("ready", () => oc.calls.some((c) => c.name === "ready"));
  assert.equal(existsSync(join(oc.dir, "problem")), false);
  // An `opencode` the worker runs itself does not get Quark's configuration.
  assert.equal(process.env.OPENCODE_CONFIG_CONTENT, undefined);
});

test("with no tools it says why, and still signals turns", async () => {
  const oc = await start({ status: { status: "failed", error: "connection refused" } });
  await until("the reason", () => existsSync(join(oc.dir, "problem")));
  assert.match(readFileSync(join(oc.dir, "problem"), "utf8"), /MCP server \(failed: connection refused\)/);
  oc.emit("execution.started");
  oc.emit("execution.succeeded");
  await until("the turn's end", () => oc.turns().includes("turn_end"));
  assert.deepEqual(oc.calls.map((c) => c.name), ["busy", "turn_end"]);
});

test("a form is forwarded with OpenCode's field names and dropped fields said", async () => {
  const oc = await start();
  oc.formAsked(
    {
      id: "form_1",
      title: "Pick",
      fields: [
        { key: "n", type: "number", title: "N", minimum: 1, maximum: 9 },
        { key: "s", type: "string", minLength: 2, maxLength: 4, pattern: "^a+$" },
        { key: "m", type: "multiselect", minItems: 1, maxItems: 2, options: [{ value: "x", label: "X" }] },
        { key: "u", type: "external", url: "https://example.test/approve" },
        { key: "gone", title: "no type" },
        { type: "string", title: "no key" },
      ],
    },
    "ses_main",
  );
  await until("form_asked", () => oc.calls.some((c) => c.name === "form_asked"));
  const body = oc.calls.find((c) => c.name === "form_asked").body;
  const byKey = Object.fromEntries(body.fields.map((f) => [f.key, f]));
  assert.equal(byKey.n.minimum, 1);
  assert.equal(byKey.n.maximum, 9);
  assert.equal(byKey.s.minLength, 2);
  assert.equal(byKey.s.pattern, "^a+$");
  assert.equal(byKey.m.maxItems, 2);
  assert.equal(byKey.u.url, "https://example.test/approve");
  assert.deepEqual(body.dropped, ["gone", "(unnamed field)"]);
});

test("a form event quarkd refuses is retried until accepted", async () => {
  let refused = 0;
  const oc = await start({
    hook: (call, res) => {
      if (call.name === "form_asked" && refused < 2) {
        refused++;
        res.writeHead(503).end("{}");
        return;
      }
      res.writeHead(200).end("{}");
    },
  });
  oc.formAsked({ id: "form_1", title: "Pick", fields: [] }, "ses_main");
  await until("form_asked accepted", () => oc.calls.filter((c) => c.name === "form_asked").length >= 3);
  const asks = oc.calls.filter((c) => c.name === "form_asked");
  assert.equal(new Set(asks.map((c) => c.key)).size, 1, "same idempotency key on every retry");
});

test("a refused answer is tried once, reported once, and a new answer id is tried", async () => {
  const replies = [];
  let answerId = "ans_1";
  const oc = await start({
    hook: (call, res) => {
      if (call.method === "GET" && call.url.endsWith("/form-answer/form_1")) {
        res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ id: answerId, answer: { q0: "a" } }));
        return;
      }
      if (call.method === "GET" && call.url.includes("/form-cancel/")) {
        res.writeHead(404).end("{}");
        return;
      }
      res.writeHead(200).end("{}");
    },
    form: {
      list: async () => ({ data: [{ id: "form_1" }] }),
      reply: async ({ formID, answer }) => {
        replies.push({ formID, answer });
        throw new Error("refused by OpenCode");
      },
      cancel: async () => {},
    },
  });
  oc.formAsked({ id: "form_1", title: "Pick", fields: [{ key: "q0", type: "string", options: [{ value: "a", label: "A" }] }] }, "ses_main");
  await until("refusal reported", () => oc.calls.some((c) => c.name === "form_reply_failed"));
  await new Promise((r) => setTimeout(r, 1200));
  assert.equal(replies.length, 1, "one try for ans_1, not a flood");
  assert.equal(oc.calls.filter((c) => c.name === "form_reply_failed").length, 1);
  assert.equal(oc.calls.find((c) => c.name === "form_reply_failed").body.answer_id, "ans_1");
  answerId = "ans_2";
  // Wait for the second refusal hook itself: `reply` records the
  // try before throwing, so the hook can still be in flight.
  await until("second refusal reported", () => oc.calls.filter((c) => c.name === "form_reply_failed").length >= 2);
  assert.equal(replies.length, 2);
  const failed = oc.calls.filter((c) => c.name === "form_reply_failed");
  assert.equal(failed.length, 2);
  assert.equal(failed[1].body.answer_id, "ans_2");
});

test("on resubscribe a form opened while the stream was down is asked and a gone one is closed", async () => {
  const oc = await start({
    breakAfter: 1,
    formList: [{ id: "frm_new", sessionID: "ses_main", title: "New?", fields: [{ key: "q0", type: "string", options: [{ value: "a", label: "A" }] }] }],
  });
  oc.formAsked({ id: "frm_old", title: "Old?", fields: [] }, "ses_main");
  await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  // Wake the stream so it hits the break point.
  oc.emit("execution.started");
  // The stream breaks after the first event; resubscribe lists
  // frm_new (opened while down) and not frm_old (gone).
  await until("new form asked", () => oc.calls.filter((c) => c.name === "form_asked").some((c) => c.body.form_id === "frm_new"));
  await until("gone form closed", () => oc.calls.some((c) => c.name === "form_cancelled" && c.body.form_id === "frm_old"));
});

test("a stream breaking while a form is handled resubscribes without an unhandled rejection", async () => {
  const rejections = [];
  const onRejection = (e) => rejections.push(e);
  process.on("unhandledRejection", onRejection);
  try {
    const oc = await start({
      throwAfter: 1,
      formList: [{ id: "frm_new", sessionID: "ses_main", title: "New?", fields: [{ key: "q0", type: "string", options: [{ value: "a", label: "A" }] }] }],
    });
    oc.formAsked({ id: "frm_1", title: "Pick", fields: [] }, "ses_main");
    await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
    // The next fetch is already running while the form is handled;
    // this event makes the stream throw instead of yielding.
    oc.emit("execution.started");
    await until("resubscribe lists the new form", () =>
      oc.calls.filter((c) => c.name === "form_asked").some((c) => c.body.form_id === "frm_new"));
    await new Promise((r) => setTimeout(r, 300));
    assert.deepEqual(rejections, []);
  } finally {
    process.off("unhandledRejection", onRejection);
  }
});

test("a form delivered twice is asked once", async () => {
  const oc = await start({});
  oc.formAsked({ id: "form_1", title: "Pick", fields: [] }, "ses_main");
  await until("form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  oc.formAsked({ id: "form_1", title: "Pick", fields: [] }, "ses_main");
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(oc.calls.filter((c) => c.name === "form_asked").length, 1);
});

async function untilLong(what, check) {
  for (let i = 0; i < 2000; i++) {
    if (check()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  assert.fail(`timed out waiting for ${what}`);
}

test("a form.list that fails once is retried and the closed form is reported without another disconnect", async () => {
  let lists = 0;
  const oc = await start({
    breakAfter: 1,
    form: {
      list: async () => {
        lists++;
        if (lists === 1) throw new Error("list failed once");
        return { data: [] };
      },
      reply: async () => {},
      cancel: async () => {},
    },
  });
  oc.formAsked({ id: "frm_old", title: "Old?", fields: [] }, "ses_main");
  await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  oc.emit("execution.started");
  await until("gone form closed after a retry", () => oc.calls.some((c) => c.name === "form_cancelled" && c.body.form_id === "frm_old"));
  assert.equal(lists, 2, "one failed list, then one retry");
});

test("a form that opens during a retry stays open", async () => {
  let lists = 0;
  const oc = await start({
    breakAfter: 1,
    form: {
      list: async () => {
        lists++;
        if (lists === 1) throw new Error("list failed once");
        return {
          data: [{ id: "frm_new", sessionID: "ses_main", title: "New?", fields: [{ key: "q0", type: "string", options: [{ value: "a", label: "A" }] }] }],
        };
      },
      reply: async () => {},
      cancel: async () => {},
    },
  });
  oc.formAsked({ id: "frm_old", title: "Old?", fields: [] }, "ses_main");
  await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  oc.emit("execution.started");
  await until("the retry is pending", () => lists >= 1);
  oc.formAsked({ id: "frm_new", title: "New?", fields: [] }, "ses_main");
  await until("new form asked", () => oc.calls.filter((c) => c.name === "form_asked").some((c) => c.body.form_id === "frm_new"));
  await until("gone form closed", () => oc.calls.some((c) => c.name === "form_cancelled" && c.body.form_id === "frm_old"));
  // The retry that closed frm_old listed frm_new as live, so it
  // stays open; no further list is pending.
  assert.equal(oc.calls.filter((c) => c.name === "form_cancelled").some((c) => c.body.form_id === "frm_new"), false, "the new form must stay open");
});

test("a session that is gone ends the retries and closes its forms", async () => {
  let lists = 0;
  const oc = await start({
    breakAfter: 1,
    form: {
      list: async () => {
        lists++;
        throw new Error("SessionNotFoundError: Session not found: ses_main");
      },
      reply: async () => {},
      cancel: async () => {},
    },
  });
  oc.formAsked({ id: "frm_old", title: "Old?", fields: [] }, "ses_main");
  await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  oc.emit("execution.started");
  await until("gone form closed", () => oc.calls.some((c) => c.name === "form_cancelled" && c.body.form_id === "frm_old"));
  await new Promise((r) => setTimeout(r, 2_500));
  assert.equal(lists, 1, "no retries for a session OpenCode no longer has");
});

test("stopping the plugin ends pending retries", async () => {
  let lists = 0;
  const oc = await start({
    breakAfter: 1,
    form: {
      list: async () => {
        lists++;
        throw new Error("list failed");
      },
      reply: async () => {},
      cancel: async () => {},
    },
  });
  oc.formAsked({ id: "frm_old", title: "Old?", fields: [] }, "ses_main");
  await until("first form asked", () => oc.calls.some((c) => c.name === "form_asked"));
  oc.emit("execution.started");
  await until("the retry is pending", () => lists >= 1);
  await oc.stop();
  await new Promise((r) => setTimeout(r, 2_500));
  assert.equal(lists, 1, "no retry after the plugin stopped");
});

test("a form_replied refused for longer than the old three tries is still sent", async () => {
  let refused = 0;
  const oc = await start({
    hook: (call, res) => {
      if (call.name === "form_replied" && refused < 5) {
        refused++;
        res.writeHead(503).end("{}");
        return;
      }
      res.writeHead(200).end("{}");
    },
  });
  oc.emitRaw("form.replied", { id: "frm_1", sessionID: "ses_main", answer: { q0: "a" } });
  await untilLong("form_replied accepted after five refusals", () => oc.calls.filter((c) => c.name === "form_replied").length >= 6);
  assert.equal(new Set(oc.calls.filter((c) => c.name === "form_replied").map((c) => c.key)).size, 1);
});
