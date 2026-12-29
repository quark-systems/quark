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
const FORM_CREATED = "form.created";
const FORM_REPLIED = "form.replied";
const FORM_CANCELLED = "form.cancelled";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function postOnce(name: string, body?: unknown, id = crypto.randomUUID()): Promise<boolean> {
  // quarkd records a call sent again under the same key once.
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
    return res.status < 500;
  } catch {
    return false;
  }
}

// Form events are durable: sent again, in order, until quarkd accepts
// them or the plugin stops. A form answered while quarkd was away
// must still be reported when it comes back; dropping after three
// tries left it open for ever.
let durableQueue: Promise<void> = Promise.resolve();
function durableSignal(name: string, body?: unknown): void {
  durableQueue = durableQueue.then(async () => {
    const id = crypto.randomUUID();
    let wait = 1_000;
    while (!stopFlag) {
      if (await postOnce(name, body, id)) return;
      await sleep(wait);
      wait = Math.min(wait * 2, 10_000);
    }
  });
}

let stopFlag = false;

async function post(name: string, body?: unknown): Promise<void> {
  const id = crypto.randomUUID();
  for (let attempt = 1; attempt <= 3; attempt++) {
    if (await postOnce(name, body, id)) return;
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
    // Forms open, by form id and by session: a reply or cancel
    // through the API removes one, and polling stops. Subagent
    // sessions' forms block the main session's screen too, so they
    // are watched the same way. Known open forms per session are
    // also the basis of the resubscribe reconcile below.
    const openForms = new Set<string>();
    const openBySession = new Map<string, Set<string>>();
    const knownForm = (sessionID: string, formID: string, open: boolean) => {
      if (open) openForms.add(formID);
      else openForms.delete(formID);
      let set = openBySession.get(sessionID);
      if (!set) { set = new Set(); openBySession.set(sessionID, set); }
      if (open) set.add(formID); else set.delete(formID);
      if (set.size === 0) openBySession.delete(sessionID);
    };
    // Every session seen, so a resubscribe can list all of them,
    // not only sessions with a form we already know.
    const seenSessions = new Set<string>();
    // Answer and cancel ids already tried: one try per request, then
    // it is dropped. A refused answer is reported once; the
    // coordinator's next answer carries a new id and is tried.
    const triedAnswers = new Map<string, Set<string>>();
    const tried = (kind: string, formID: string, id: string): boolean => {
      const k = `${kind}:${formID}`;
      let s = triedAnswers.get(k);
      if (!s) { s = new Set(); triedAnswers.set(k, s); }
      if (s.has(id)) return true;
      s.add(id);
      return false;
    };
    const watchForm = async (sessionID: string, formID: string) => {
      while (!stop && openForms.has(formID)) {
        try {
          const cancel = await fetch(`${HOOK_URL}/form-cancel/${formID}`, {
            headers: { ...authHeaders },
            signal: AbortSignal.timeout(2_000),
          });
          if (cancel.ok) {
            const { id } = await cancel.json().catch(() => ({}));
            if (!tried("cancel", formID, id ?? "")) {
              try {
                await ctx.session.form.cancel({ sessionID, formID });
                return;
              } catch (e) {
                durableSignal("form_reply_failed", {
                  tool: "form_reply_failed",
                  form_id: formID,
                  session_id: sessionID,
                  error: `cancel refused: ${String(e)}`,
                  answer_id: id,
                });
                // This cancel request is dropped; keep watching for
                // an answer (or a new cancel request).
              }
            }
          }
          const res = await fetch(`${HOOK_URL}/form-answer/${formID}`, {
            headers: { ...authHeaders },
            signal: AbortSignal.timeout(2_000),
          });
          if (res.ok) {
            const { id, answer } = await res.json();
            if (!tried("answer", formID, id ?? "")) {
              try {
                await ctx.session.form.reply({ sessionID, formID, answer });
                return;
              } catch (e) {
                durableSignal("form_reply_failed", {
                  tool: "form_reply_failed",
                  form_id: formID,
                  session_id: sessionID,
                  error: String(e),
                  answer_id: id,
                });
                // This answer is dropped; a new answer (new id) is
                // tried when the coordinator gives one.
              }
            }
          }
        } catch {
          // quarkd may be restarting; keep polling.
        }
        await sleep(500);
      }
    };

    // Ask a form as a decision, from a form.created event or from
    // form.list on reconcile. Sanitised: a field that does not
    // parse must not drop the whole form, which would unblock
    // typing into it; say which fields were left out instead.
    const askForm = async (form: any, sessionID: string) => {
      // A form both listed by reconcile and in the event buffer
      // would be asked twice and get two watchers.
      if (typeof form?.id === "string" && openForms.has(form.id)) return;
      const formSession = form.sessionID ?? sessionID;
      if (formSession) seenSessions.add(formSession);
      const nested = (await nestedState(formSession)) === true;
      const dropped: string[] = [];
      const fields: any[] = [];
      for (const f of Array.isArray(form.fields) ? form.fields : []) {
        if (!f || typeof f.key !== "string" || typeof f.type !== "string") {
          dropped.push(typeof f?.key === "string" ? f.key : "(unnamed field)");
          continue;
        }
        fields.push({
          key: f.key,
          title: typeof f.title === "string" ? f.title : "",
          description: typeof f.description === "string" ? f.description : "",
          type: f.type,
          options: (Array.isArray(f.options) ? f.options : [])
            .filter((o: any) => o && typeof o.value === "string")
            .map((o: any) => ({
              value: o.value,
              label: typeof o.label === "string" ? o.label : o.value,
              description: typeof o.description === "string" ? o.description : "",
            })),
          required: f.required === true,
          custom: f.custom === true,
          // OpenCode's names: minimum/maximum, minLength/maxLength,
          // minItems/maxItems.
          ...(typeof f.minimum === "number" ? { minimum: f.minimum } : typeof f.min === "number" ? { minimum: f.min } : {}),
          ...(typeof f.maximum === "number" ? { maximum: f.maximum } : typeof f.max === "number" ? { maximum: f.max } : {}),
          ...(typeof f.minLength === "number" ? { minLength: f.minLength } : {}),
          ...(typeof f.maxLength === "number" ? { maxLength: f.maxLength } : {}),
          ...(typeof f.pattern === "string" ? { pattern: f.pattern } : {}),
          ...(typeof f.minItems === "number" ? { minItems: f.minItems } : {}),
          ...(typeof f.maxItems === "number" ? { maxItems: f.maxItems } : {}),
          ...(typeof f.url === "string" ? { url: f.url } : {}),
        });
      }
      knownForm(formSession, form.id, true);
      durableSignal("form_asked", {
        tool: "form_asked",
        form_id: form.id,
        session_id: formSession,
        title: typeof form.title === "string" ? form.title : "",
        fields,
        dropped,
        nested,
      });
      void watchForm(formSession, form.id);
    };

    // OpenCode 2.6.7 answers `form.list` for a session that no
    // longer exists with a `SessionNotFoundError` (HTTP 404), not
    // with an empty list: its forms are gone for good, so close
    // them and stop asking for the session instead of retrying.
    const sessionGone = (e: any): boolean => {
      if (e?._tag === "SessionNotFoundError") return true;
      if (e?.status === 404 || e?.response?.status === 404 || e?.statusCode === 404) return true;
      const text = String(e?.message ?? e);
      return text.includes("SessionNotFound") || text.includes("Session not found");
    };
    const closeKnownForms = (sessionID: string) => {
      for (const formID of [...(openBySession.get(sessionID) ?? [])]) {
        knownForm(sessionID, formID, false);
        durableSignal("form_cancelled", {
          tool: "form_cancelled",
          form_id: formID,
          session_id: sessionID,
        });
      }
    };
    // One session's reconcile: "ok" when the list came back,
    // "gone" when the session no longer exists, "failed" otherwise.
    const reconcileSession = async (sessionID: string): Promise<"ok" | "gone" | "failed"> => {
      try {
        const listed = await ctx.session.form.list({ sessionID });
        const entries = listed?.data ?? listed ?? [];
        const live = new Set<string>();
        for (const entry of entries) {
          if (!entry || typeof entry.id !== "string") continue;
          live.add(entry.id);
          if (!openForms.has(entry.id)) {
            await askForm(entry, sessionID);
          }
        }
        for (const formID of [...(openBySession.get(sessionID) ?? [])]) {
          if (!live.has(formID)) {
            knownForm(sessionID, formID, false);
            durableSignal("form_cancelled", {
              tool: "form_cancelled",
              form_id: formID,
              session_id: sessionID,
            });
          }
        }
        return "ok";
      } catch (e) {
        return sessionGone(e) ? "gone" : "failed";
      }
    };
    // Sessions whose `form.list` failed, with when to ask again
    // and the next wait (1 s, doubling to 30 s). Retried in turn
    // with the event loop below, never beside it: a list taken
    // before a new form opened would close that form.
    const retries = new Map<string, { due: number; wait: number }>();
    const scheduleRetry = (sessionID: string, wait: number) => {
      retries.set(sessionID, { due: Date.now() + wait, wait });
    };
    const handleReconcile = async (sessionID: string) => {
      const result = await reconcileSession(sessionID);
      if (result === "gone") {
        closeKnownForms(sessionID);
        seenSessions.delete(sessionID);
        retries.delete(sessionID);
      } else if (result === "failed") {
        const wait = Math.min((retries.get(sessionID)?.wait ?? 1_000) * 2, 30_000);
        // The first failure after a resubscribe waits 1 s, not 2:
        // the initial attempt already waited for the stream.
        scheduleRetry(sessionID, retries.has(sessionID) ? wait : 1_000);
      } else {
        retries.delete(sessionID);
      }
    };
    // After subscribing again (the event stream broke), list the
    // main session and every session seen: ask forms that opened
    // while the stream was down and are still open, and close
    // known forms that are no longer there.
    const reconcile = async () => {
      for (const sessionID of [...seenSessions]) {
        await handleReconcile(sessionID);
      }
    };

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
        .subscribe({ types: [STARTED, ...ENDED, ENQUEUED, DELIVERED, PERMISSION_ASKED, PERMISSION_REPLIED, FORM_CREATED, FORM_REPLIED, FORM_CANCELLED] })
        [Symbol.asyncIterator]();
      // `subscribe` returns an async generator, which does not
      // start until the first `next()` (verified against 2.6.7):
      // start it before reconciling, or a form opening during the
      // reconcile is missed by both. The first event waits here.
      // A fetch started ahead of handling can reject while handling
      // (or the reconcile) is awaited: the no-op catch keeps that
      // from surfacing as an unhandled rejection, and the later
      // `await step` still throws, resubscribing as before.
      const nextStep = () => {
        const s = events.next();
        s.catch(() => {});
        return s;
      };
      let step = nextStep();
      // Resubscribed after the stream broke: make up for form
      // events missed while it was down, for every session seen.
      // Sessions that fail here are retried in the loop below.
      await reconcile();
      for (;;) {
        // Wait for the next event or the next retry, whichever
        // comes first. A retry keeps the pending `step`: it is
        // not started again, so no event is lost or reordered,
        // and a list taken only after every event handled so
        // far cannot close a form that opened meanwhile.
        let event: any;
        let done: boolean;
        if (retries.size === 0) {
          ({ value: event, done } = await step);
        } else {
          const [sessionID, retry] = [...retries].sort((a, b) => a[1].due - b[1].due)[0];
          const raced = await Promise.race([
            step.then((r) => ({ kind: "event" as const, ...r })),
            sleep(Math.max(0, retry.due - Date.now())).then(() => ({ kind: "retry" as const })),
          ]);
          if (raced.kind === "retry") {
            // One session at a time, in turn with the event loop.
            await handleReconcile(sessionID);
            continue;
          }
          ({ value: event, done } = raced);
        }
        if (done) return;
        // Start the next fetch before handling this event, so the
        // stream keeps running while handling (and any await in it)
        // takes its time.
        step = nextStep();
        const { sessionID, inboxID, item } = event.data;
        if (sessionID) seenSessions.add(sessionID);
        if (event.type === FORM_CREATED) {
          await askForm(event.data.form ?? {}, sessionID);
          continue;
        }
        if (event.type === FORM_REPLIED) {
          knownForm(sessionID, event.data.id, false);
          durableSignal("form_replied", {
            tool: "form_replied",
            form_id: event.data.id,
            session_id: sessionID,
            answer: event.data.answer ?? {},
          });
          continue;
        }
        if (event.type === FORM_CANCELLED) {
          knownForm(sessionID, event.data.id, false);
          durableSignal("form_cancelled", {
            tool: "form_cancelled",
            form_id: event.data.id,
            session_id: sessionID,
          });
          continue;
        }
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
      stopFlag = true;
      void events?.return?.();
    };
  },
};
