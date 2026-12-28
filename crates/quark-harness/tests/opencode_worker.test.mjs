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
async function start({ status = { status: "connected" }, answer = () => 200, failGet = 0, noHook = false } = {}) {
  const calls = [];
  const quarkd = createServer((req, res) => {
    const call = { name: req.url.split("/").pop(), key: req.headers["idempotency-key"] };
    calls.push(call);
    res.writeHead(answer(calls.length)).end("{}");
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
  async function* subscribe({ types }) {
    while (!closed) {
      while (queue.length) {
        const e = queue.shift();
        if (types.includes(e.type)) yield e;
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
  cleanups.push(async () => {
    closed = true;
    const stopping = unload?.();
    wake();
    await stopping;
  });
  const emit = (type, data = {}, sessionID = "ses_main") => {
    queue.push({ type: `session.${type}`, data: { sessionID, ...data } });
    wake();
  };
  const message = (inboxID) => {
    emit("inbox.enqueued", { inboxID, item: { type: "user" } });
  };
  const turns = () => calls.map((c) => c.name).filter((n) => n !== "ready");
  return { calls, dir, emit, message, turns, hooks };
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
