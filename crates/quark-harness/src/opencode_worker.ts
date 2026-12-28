// Quark's worker plugin for OpenCode, written by quarkd beside the worker's
// brief and named in the configuration Quark adds for that one launch
// (`opencode.rs`). It tells quarkd when a turn starts and ends and when
// OpenCode asks for permission (`QUARK_HOOK_URL`), picking up the person's
// answer for a permission request and replying to OpenCode with it, and
// says `ready` once OpenCode has Quark's tools. The
// tools themselves come from quarkd's MCP server, which OpenCode calls
// directly. Rewritten on every launch; edits are lost.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const HOOK_URL = process.env.QUARK_HOOK_URL;
const TOKEN = process.env.QUARK_WORKER_TOKEN;
const authHeaders = TOKEN ? { Authorization: `Bearer ${TOKEN}` } : {};
// quarkd puts this file's text in its log when `ready` does not come.
const PROBLEM_FILE = fileURLToPath(new URL("./problem", import.meta.url));
// Less than quarkd waits for `ready` (30 s), so the reason is there by then.
const TOOLS_WAIT_MS = 25_000;

const STARTED = "session.execution.started";
const ENDED = [
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
];
const ENQUEUED = "session.inbox.enqueued";
const DELIVERED = "session.inbox.delivered";
const PERMISSION_ASKED = "permission.asked";
const PERMISSION_REPLIED = "permission.replied";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function post(name: string, body?: unknown): Promise<void> {
  // quarkd records a call sent again under the same key once.
  const id = crypto.randomUUID();
  for (let attempt = 1; attempt <= 3; attempt++) {
    try {
      const res = await fetch(`${HOOK_URL}/${name}`, {
        method: "POST",
        headers: {
          ...authHeaders,
          "Idempotency-Key": id,
          ...(body === undefined ? {} : { "content-type": "application/json" }),
        },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(5_000),
      });
      if (res.status < 500) return;
    } catch {
      // quarkd may be restarting.
    }
    await sleep(1_000 * attempt);
  }
}

// One at a time: a turn's end must not overtake its start.
let queue: Promise<void> = Promise.resolve();
function signal(name: string, body?: unknown): void {
  queue = queue.then(() => post(name, body));
}

function problem(why: string): void {
  try {
    writeFileSync(PROBLEM_FILE, `${why}\n`, { mode: 0o600 });
  } catch {
    // quarkd still logs that the tools are missing, without the reason.
  }
}

async function waitForTools(ctx: any, stopped: () => boolean): Promise<void> {
  const deadline = Date.now() + TOOLS_WAIT_MS;
  let status: any;
  while (!stopped()) {
    try {
      const { data } = await ctx.mcp.list();
      status = data.find((s: any) => s.name === "quark")?.status;
    } catch (e) {
      status = { status: "unknown", error: String(e) };
    }
    if (status?.status === "connected") return signal("ready");
    if (status?.status === "failed" || Date.now() > deadline) break;
    await sleep(250);
  }
  if (stopped()) return;
  const why = [status?.status ?? "not configured", status?.error].filter(Boolean).join(": ");
  problem(`OpenCode has no connection to Quark's MCP server (${why})`);
}

export default {
  id: "quark-worker",
  async setup(ctx: any) {
    // OpenCode has read Quark's configuration. An `opencode` the worker runs itself is not
    // the worker, and must not signal turns in its name.
    if (ctx.options?.variable) delete process.env[ctx.options.variable];
    let stop = false;
    let events: AsyncIterator<any> | undefined;
    // Sessions OpenCode starts for a subagent run inside the worker's turn.
    // `null` when the session could not be told apart after retries: turn
    // signals treat that as "not nested" (as before), but the Quark-tool
    // guards below treat it as "refuse" — a subagent's `done` must not
    // slip through on a failed lookup.
    const nested = new Map<string, boolean>();
    const nestedState = async (sessionID: string): Promise<boolean | null> => {
      const known = nested.get(sessionID);
      if (known !== undefined) return known;
      for (let attempt = 0; attempt < 3; attempt++) {
        try {
          const got = await ctx.session.get({ sessionID });
          const isNested = Boolean((got?.data ?? got)?.parentID);
          nested.set(sessionID, isNested);
          return isNested;
        } catch {
          if (attempt < 2) await sleep(200);
        }
      }
      return null;
    };
    const isNested = async (sessionID: string): Promise<boolean> => (await nestedState(sessionID)) === true;

    // Only the worker's main session may use Quark's tools. A subagent
    // session (any session with a parent, however deep) gets the same
    // token, so it must be kept out here: a subagent calling `done`
    // would finish the whole task. `recall` is read-only and stays open.
    // Three hooks, each a backstop for the others: hide the tools from
    // the model, deny the permission, and refuse the call itself. The
    // message tells the subagent to return its result instead of retrying.
    // Every tool of the `quark` server is closed, whatever its name —
    // only `recall` (read-only) stays open — so a tool added later needs
    // no second list. OpenCode names them `quark_<tool>`; a bare `done`
    // or `report` from another server is not Quark's and stays open.
    const REFUSAL =
      "Quark tools are only for the main session. Return your result to the agent that started you; do not call a Quark tool and do not retry it.";
    const UNKNOWN =
      "Quark could not tell which session this is, so it is refusing this Quark tool. The main session may call it again.";
    const isQuarkTool = (name: unknown): boolean => {
      if (typeof name !== "string") return false;
      if (!name.startsWith("quark_") && !name.startsWith("quark.")) return false;
      return name.slice(6) !== "recall";
    };
    try {
      await ctx.session.hook("context", async (event: any) => {
        if (!event?.tools || (await nestedState(event.sessionID)) === false) return;
        for (const key of Object.keys(event.tools)) {
          if (isQuarkTool(key)) delete event.tools[key];
        }
      });
    } catch { /* older OpenCode without session hooks: the other hooks still guard */ }
    try {
      await ctx.permission.hook("evaluate", async (event: any) => {
        if (!isQuarkTool(event?.action)) return;
        const state = await nestedState(event.sessionID);
        if (state === false) return;
        event.effect = "deny";
        event.message = state === null ? UNKNOWN : REFUSAL;
      });
    } catch { /* see above */ }
    try {
      await ctx.tool.hook("execute.before", async (event: any) => {
        const sessionID = event?.sessionID ?? event?.context?.sessionID;
        const tool = event?.tool ?? event?.toolID ?? event?.name;
        if (!isQuarkTool(tool) || !sessionID) return;
        const state = await nestedState(sessionID);
        if (state === true) throw new Error(REFUSAL);
        if (state === null) throw new Error(UNKNOWN);
      });
    } catch { /* see above */ }

    // The rest needs quarkd: turn signals, permissions and `ready`.
    if (!HOOK_URL) return;

    // Permission requests open, by request id: a reply in the terminal
    // (or through `watchPermission`) removes one, and polling stops.
    const openPermissions = new Set<string>();
    // Pick up the person's answer for one request and reply to OpenCode
    // with it. Without an answer the request waits, as it would in the
    // terminal; a reply that fails leaves it there too.
    const watchPermission = async (sessionID: string, requestID: string) => {
      openPermissions.add(requestID);
      while (!stop && openPermissions.has(requestID)) {
        try {
          const res = await fetch(`${HOOK_URL}/permission-answer/${requestID}`, {
            headers: { ...authHeaders },
            signal: AbortSignal.timeout(2_000),
          });
          if (res.ok) {
            const { decision } = await res.json();
            if (decision === "once" || decision === "always" || decision === "reject") {
              try {
                await ctx.permission.reply({ sessionID, requestID, decision });
              } catch (e) {
                problem(`OpenCode would not take the answer for ${requestID}: ${String(e)}`);
              }
              return;
            }
          }
        } catch {
          // quarkd may be restarting; keep polling.
        }
        await sleep(500);
      }
    };

    const follow = async () => {
      // Messages a person or Quark sent that the agent has yet to read.
      const messages = new Set<string>();
      // The message that opens a turn is read as part of its start.
      let opening = false;
      events = ctx.event
        .subscribe({ types: [STARTED, ...ENDED, ENQUEUED, DELIVERED, PERMISSION_ASKED, PERMISSION_REPLIED] })
        [Symbol.asyncIterator]();
      for (;;) {
        const { value: event, done } = await events!.next();
        if (done) return;
        const { sessionID, inboxID, item } = event.data;
        if (event.type === ENQUEUED) {
          if (item?.type === "user") messages.add(inboxID);
          continue;
        }
        if (event.type === PERMISSION_ASKED) {
          // Forward what OpenCode asks for, without its metadata: that
          // can hold file contents, and Quark shows the request as it
          // is, never acts on it.
          signal("permission_asked", {
            tool: "permission_asked",
            request_id: event.data.id,
            session_id: sessionID,
            action: event.data.action,
            resources: Array.isArray(event.data.resources) ? event.data.resources : [],
            save: Array.isArray(event.data.save) ? event.data.save : [],
          });
          void watchPermission(sessionID, event.data.id);
          continue;
        }
        if (event.type === PERMISSION_REPLIED) {
          openPermissions.delete(event.data.requestID);
          signal("permission_replied", {
            tool: "permission_replied",
            request_id: event.data.requestID,
            session_id: sessionID,
            reply: event.data.reply,
          });
          continue;
        }
        if (await isNested(sessionID)) continue;
        if (event.type === STARTED) {
          opening = true;
          signal("busy");
        } else if (event.type === DELIVERED) {
          // One read in the middle of a turn: quarkd marks the steering
          // message read.
          if (messages.delete(inboxID) && !opening) signal("busy");
          opening = false;
        } else {
          signal("turn_end");
        }
      }
    };
    void (async () => {
      while (!stop) {
        try {
          await follow();
        } catch {
          // Subscribed again below.
        }
        if (!stop) await sleep(1_000);
      }
    })();
    void waitForTools(ctx, () => stop);

    return () => {
      stop = true;
      void events?.return?.();
    };
  },
};
