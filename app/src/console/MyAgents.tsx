// "Your agents": the coding agents a person has connected with their own account, the same list
// on Home and on Your account. A person connects each once, and every project they run uses it.
// Connecting pastes a token or key into the one secret field; it is checked, stored sealed at the
// Quark Cluster's edge and never shown again. Disconnecting asks first.
import React, { useCallback, useEffect, useState } from "react";
import { AGENTS } from "../agentCatalog";
import { AgentRow, Banner, CopyField, Dialog, EmptyState, SecretField, Spinner, useToast } from "../ui";
import { ButtonLink } from "../ui/button";
import { api, type AgentPolicy, type ChatGptCode, type ChatGptFinish, type MyAgent } from "./api";
import { policyFor, PROJECT_AGENTS } from "./Agents";

/** What a person stores for each agent (quark-control PERSON_AGENT_KINDS), and how they get it. */
export const MY_AGENTS: { kind: string; harness: string; method: "subscription" | "api_key"; what: string; vendor: string; command?: string; steps: string }[] = [
  { kind: "claude", harness: "claude-code", method: "subscription", what: "Claude subscription", vendor: "Anthropic", command: "claude setup-token", steps: "Paste the token it prints" },
  { kind: "kiro", harness: "kiro", method: "api_key", what: "Kiro API key", vendor: "AWS", steps: "Make an API key in Kiro's settings, then paste it" },
  { kind: "bob", harness: "bob", method: "api_key", what: "Bob API key", vendor: "IBM", steps: "Make an API key in IBM Bob's settings, then paste it" },
  { kind: "codex", harness: "codex", method: "api_key", what: "OpenAI API key", vendor: "OpenAI", steps: "Make an API key in the OpenAI platform's API keys page, then paste it" },
];

/** Codex can also sign in with the person's ChatGPT plan, through OpenAI's own sign-in page. */
const CHATGPT_KIND = "codex";

/** Claude Code can also sign in with the person's Anthropic API key instead of a subscription's token. */
export const CLAUDE_API_KEY: (typeof MY_AGENTS)[number] = {
  kind: "claude", harness: "claude-code", method: "api_key", what: "Anthropic API key", vendor: "Anthropic",
  steps: "Make an API key in the Claude Console's API keys page, then paste it",
};

/** What the saved sign-in is, in words: Codex's is a ChatGPT plan or an API key, Claude's a subscription or an API key. */
function whatOf(a: (typeof MY_AGENTS)[number], saved: MyAgent | undefined): string {
  if (a.kind === CHATGPT_KIND && saved?.method === "subscription") return saved.plan ? `ChatGPT ${planName(saved.plan)} plan` : "ChatGPT plan";
  if (a.kind === CLAUDE_API_KEY.kind && saved?.method === "api_key") return CLAUDE_API_KEY.what;
  return a.what;
}

const planName = (p: string) => p.length <= 4 ? p.charAt(0).toUpperCase() + p.slice(1) : p;

const nameOf = (harness: string) => AGENTS.find((a) => a.harness === harness)?.name ?? harness;
const dayOf = (ts: string) => new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });

/** How much of the sign-in's quota is left, as the person's runtime last read it. */
function quotaText(saved: MyAgent): string | null {
  const q = saved.quota;
  if (!q || q.state !== "known" || typeof q.remaining_percent !== "number") return null;
  return q.remaining_percent <= 0 ? "out of quota" : `${Math.round(q.remaining_percent)}% of quota left`;
}

/** One line on a person's agent: how it is connected, or what connecting takes. */
export function myAgentLine(a: (typeof MY_AGENTS)[number], saved: MyAgent | undefined, allowed: boolean, org?: string, here?: RuntimeSignIn): string {
  if (saved?.state === "broken") return `${a.vendor} stopped accepting your ${whatOf(a, saved)}. Connect it again.`;
  if (saved) {
    const chatgpt = a.kind === CHATGPT_KIND && saved.method === "subscription";
    return [`Connected with your ${whatOf(a, saved)}`, chatgpt && saved.hint && `as ${saved.hint}`, saved.since && `since ${dayOf(saved.since)}`,
      typeof saved.projects === "number" && `used by ${saved.projects} ${saved.projects === 1 ? "project" : "projects"}`,
      quotaText(saved),
      !allowed && org && `not allowed in ${org}`].filter(Boolean).join(" · ");
  }
  if (here) return `Connected in this runtime${here.hint ? ` with a ${a.command ? "token" : "key"} ending ${here.hint}` : ""} · moving to your account`;
  return allowed ? `Use your own ${a.what}` : `${org ?? "This org"} doesn't allow it`;
}

/** A sign-in that an older Quark kept inside the person's runtime, before sign-ins were kept with their account. It still works there. */
export interface RuntimeSignIn { hint?: string | null }

/** Where a person's agents are kept: Quark Cloud's `/v1/me/agents`, reached from the console or from the Quark app. */
export interface MyAgentsClient {
  myAgents: () => Promise<{ agents: MyAgent[]; ready: boolean }>;
  /** `method` only for Claude: `api_key` for an Anthropic API key, a subscription's token otherwise. */
  setMyAgent: (kind: string, key: string, method?: "subscription" | "api_key") => Promise<unknown>;
  removeMyAgent: (kind: string) => Promise<unknown>;
  /** OpenAI's sign-in for Codex with a ChatGPT plan; without these only a key can be pasted. */
  startChatGpt?: () => Promise<ChatGptCode>;
  finishChatGpt?: (c: ChatGptCode) => Promise<ChatGptFinish>;
}

/** Quark Cloud's `error.code` on a refusal, however the client carried it. */
const codeOf = (e: unknown): string | null => (e && typeof e === "object" && "code" in e && typeof e.code === "string" ? e.code : null);

export function MyAgents({ policies, org, onChange, testid = "my-agents", client = api, here }: {
  /** The org's choices, to leave out what it doesn't allow. Without them every agent is listed. */
  policies?: AgentPolicy[];
  /** The org those choices are for. */
  org?: string;
  /** After connecting or disconnecting. */
  onChange?: (agents: MyAgent[]) => void;
  testid?: string;
  /** The console's own calls unless the Quark app passes its own. */
  client?: MyAgentsClient;
  /** By agent kind: sign-ins kept only in the runtime the Quark app is looking at. Shown as connected, with a way to save them to the account. */
  here?: Record<string, RuntimeSignIn | undefined>;
}) {
  const toast = useToast();
  const [mine, setMine] = useState<{ agents: MyAgent[]; ready: boolean } | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [connecting, setConnecting] = useState<(typeof MY_AGENTS)[number] | null>(null);
  const [leaving, setLeaving] = useState<(typeof MY_AGENTS)[number] | null>(null);
  const load = useCallback(async () => {
    try { const m = await client.myAgents(); setMine(m); setErr(null); return m.agents; } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return null; }
  }, [client]);
  useEffect(() => { void load(); }, [load]);

  if (err && !mine) return <Banner tone="danger" title="Your agents didn't load.">{err}</Banner>;
  if (!mine) return <div className="rounded-l border border-line bg-surface-1 px-4 py-5"><Spinner label="Loading your agents" /></div>;
  if (!mine.ready) return <EmptyState title="Agents can't be connected here yet">This Quark Cloud has no Quark Cluster to keep them.</EmptyState>;

  const allowed = (harness: string) => !policies || policyFor(policies, harness).allowed;
  const saved = (kind: string) => mine.agents.find((m) => m.kind === kind);
  // What the org allows, and anything already connected even if the org has since turned it off.
  const rows = MY_AGENTS.filter((a) => PROJECT_AGENTS.some((p) => p.harness === a.harness) && (allowed(a.harness) || saved(a.kind) || here?.[a.kind]));
  const changed = async () => { const now = await load(); if (now) onChange?.(now); };

  return (
    <>
      <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid={testid}>
        {rows.map((a) => {
          const s = saved(a.kind);
          const local = s ? undefined : here?.[a.kind];
          return <AgentRow key={a.kind} mode="person" harness={a.harness} name={nameOf(a.harness)} testid={`my-agent-${a.kind}`}
            state={s ? (s.state === "broken" ? "broken" : "connected") : local ? "here" : "none"} status={myAgentLine(a, s, allowed(a.harness), org, local)}
            onConnect={() => setConnecting(a)} onDisconnect={() => setLeaving(a)} />;
        })}
        {rows.length === 0 && <EmptyState title="No agents are allowed yet">{org ? `An admin of ${org} chooses which agents are allowed.` : "An admin chooses which agents are allowed."}</EmptyState>}
      </div>
      {connecting && <ConnectAgent agent={connecting} client={client} onClose={() => setConnecting(null)} connected={changed} moving={!saved(connecting.kind) && !!here?.[connecting.kind]}
        ways={policies ? policyFor(policies, connecting.harness) : undefined} saved={saved(connecting.kind)} />}
      <Dialog open={!!leaving} onOpenChange={(o) => { if (!o) setLeaving(null); }} danger testid="disconnect-agent"
        title={`Disconnect ${leaving ? nameOf(leaving.harness) : ""}?`} keep="Keep it connected" action={`Disconnect ${leaving ? nameOf(leaving.harness) : ""}`} running="Disconnecting…"
        consequences={leaving ? ["Agents working with it now stop at their next step.", `Your projects cannot start new work with ${nameOf(leaving.harness)} until you connect again.`, "Quark deletes the stored sign-in."] : undefined}
        onAction={async () => { if (!leaving) return; await client.removeMyAgent(leaving.kind); await changed(); toast(`${nameOf(leaving.harness)} is disconnected`); }} />
    </>
  );
}

/** Connect one agent, the way its org allows. */
function ConnectAgent({ agent, client, onClose, connected, moving = false, ways, saved }: {
  agent: (typeof MY_AGENTS)[number]; client: MyAgentsClient; onClose: () => void; connected: () => Promise<void>;
  /** It already works from a sign-in kept in this runtime; this saves one to the account instead. */
  moving?: boolean;
  /** How the org lets people sign in to it; any way when not given. */
  ways?: { subscription: boolean; api_key: boolean };
  /** The sign-in it has now, whose way is offered first. */
  saved?: MyAgent;
}) {
  // Codex: a ChatGPT plan (OpenAI's sign-in page) or an API key, as the org allows.
  const canPlan = agent.kind === CHATGPT_KIND && !!client.startChatGpt && !!client.finishChatGpt && (ways?.subscription ?? true);
  const canKey = ways?.api_key ?? true;
  // Claude: a subscription's token or an Anthropic API key, as the org allows.
  const claude = agent.kind === CLAUDE_API_KEY.kind;
  const canToken = ways?.subscription ?? true;
  const [way, setWay] = useState<"chatgpt" | "key" | "token">(
    canPlan ? "chatgpt" : claude && canToken && !(canKey && saved?.method === "api_key") ? "token" : "key");
  if (claude) {
    const key = way === "key" || !canToken;
    return <ConnectWithSecret key={key ? "key" : "token"} agent={key ? CLAUDE_API_KEY : agent} client={client} onClose={onClose} connected={connected} moving={moving}
      method={key ? "api_key" : "subscription"}
      switchTo={key ? (canToken ? { label: "Use a Claude subscription instead", go: () => setWay("token"), testid: "use-subscription" } : undefined)
        : canKey ? { label: "Use an Anthropic API key instead", go: () => setWay("key"), testid: "use-api-key" } : undefined} />;
  }
  if (canPlan && way === "chatgpt") {
    return <ConnectChatGpt client={client} onClose={onClose} connected={connected}
      other={canKey ? () => setWay("key") : undefined} />;
  }
  return <ConnectWithSecret agent={agent} client={client} onClose={onClose} connected={connected} moving={moving}
    switchTo={canPlan ? { label: "Sign in with a ChatGPT plan instead", go: () => setWay("chatgpt"), testid: "use-chatgpt" } : undefined} />;
}

/** Codex with the person's ChatGPT plan: OpenAI shows its own sign-in page, the person enters the code shown here, and Quark Cloud finishes. */
function ConnectChatGpt({ client, onClose, connected, other }: {
  client: MyAgentsClient; onClose: () => void; connected: () => Promise<void>;
  /** Switch to pasting an API key instead. */
  other?: () => void;
}) {
  const [code, setCode] = useState<ChatGptCode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<ChatGptFinish | null>(null);
  // Ask OpenAI every few seconds whether the code was entered; OpenAI gives up on it after 15 minutes.
  useEffect(() => {
    if (!code || done || !client.finishChatGpt) return;
    let stop = false;
    const until = Date.now() + 15 * 60_000;
    const tick = async () => {
      if (stop) return;
      if (Date.now() > until) { setError("The code expired before it was entered. Start again."); setCode(null); return; }
      try {
        const r = await client.finishChatGpt!(code);
        if (stop) return;
        if (r.state === "done") { await connected(); setDone(r); return; }
      } catch (e) {
        if (stop) return;
        setError(codeOf(e) === "not_chatgpt" ? "That OpenAI account has no ChatGPT plan. Sign in with the account that has one, or use an API key."
          : e instanceof Error ? e.message : String(e));
        setCode(null);
        return;
      }
      timer = window.setTimeout(() => void tick(), code.interval * 1000);
    };
    let timer = window.setTimeout(() => void tick(), code.interval * 1000);
    return () => { stop = true; window.clearTimeout(timer); };
  }, [code, done, client, connected]);

  if (done) {
    return (
      <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} testid="agent-connected" title="Codex is connected" action="Done" onAction={() => {}}>
        Connected with your ChatGPT{done.plan ? ` ${planName(done.plan)}` : ""} plan{done.email ? ` as ${done.email}` : ""}. Every project you run can use it, and Quark keeps it signed in. You can disconnect it any time from Your account.
      </Dialog>
    );
  }
  const start = async () => {
    setError(null);
    try { setCode(await client.startChatGpt!()); } catch (e) {
      setError(codeOf(e) === "agent_not_allowed" ? "Your org doesn't allow Codex with a ChatGPT plan." : e instanceof Error ? e.message : String(e));
    }
    return false;
  };
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} testid="connect-chatgpt" title="Connect Codex" keep="Cancel"
      action={code ? "Waiting for OpenAI…" : error ? "Start again" : "Sign in with ChatGPT"} running="Starting…" canAct={!code} onAction={start}>
      <p className="m-0 text-dim">Codex uses your ChatGPT plan for your projects. You sign in on OpenAI's own page; Quark keeps the sign-in sealed, and only your projects can use it.</p>
      {code && (
        <div className="flex flex-col gap-1.5" data-testid="chatgpt-code">
          <span className="font-medium">1. Copy this code</span>
          <CopyField label="Your code" value={code.user_code} />
          <span className="font-medium">2. Open OpenAI's sign-in page, sign in, and enter the code</span>
          <ButtonLink kind="primary" href={code.verification_uri} target="_blank" rel="noreferrer" data-testid="chatgpt-open">Open OpenAI's page</ButtonLink>
          <span className="flex items-center gap-2 text-dim"><Spinner label="Waiting for you to enter the code" /></span>
        </div>
      )}
      {error && <Banner tone="danger" title="Codex isn't connected.">{error}</Banner>}
      {other && !code && <button type="button" className="self-start text-accent underline" onClick={other} data-testid="use-api-key">Use an OpenAI API key instead</button>}
    </Dialog>
  );
}

/** Connect one agent with a token or key: paste, check, done. The same dialog reconnects one that stopped working. */
function ConnectWithSecret({ agent, client, onClose, connected, moving = false, switchTo, method }: {
  agent: (typeof MY_AGENTS)[number]; client: MyAgentsClient; onClose: () => void; connected: () => Promise<void>;
  moving?: boolean;
  /** Switch to the agent's other way of signing in. */
  switchTo?: { label: string; go: () => void; testid: string };
  /** Claude only: which of its ways this is. */
  method?: "subscription" | "api_key";
}) {
  const name = nameOf(agent.harness);
  const [secret, setSecret] = useState("");
  const [state, setState] = useState<"idle" | "checking" | "error">("idle");
  const [refused, setRefused] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  if (done) {
    return (
      <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} testid="agent-connected" title={`${name} is connected`} action="Done" onAction={() => {}}>
        Connected with your {agent.what}. Every project you run can use it. You can disconnect it any time from Your account.
        {moving && " The runtime drops the older one it kept within five minutes."}
      </Dialog>
    );
  }
  const send = async () => {
    setState("checking"); setRefused(null);
    try {
      await (method ? client.setMyAgent(agent.kind, secret.trim(), method) : client.setMyAgent(agent.kind, secret.trim()));
    } catch (e) {
      // Refused: say why beside the field and keep what was pasted out of sight until it is cleared or replaced.
      const code = codeOf(e);
      setRefused(code === "token_refused"
        ? `${agent.vendor} didn't accept this ${agent.command ? "token" : "key"}. It may have expired or been copied in part. ${agent.command ? "Run the command again and paste the new one." : "Make a new one and paste it."}`
        : code === "agent_not_allowed" ? `Your org doesn't allow ${name}, so it can't be connected.`
        : e instanceof Error ? e.message : String(e));
      setState("error");
      return false;
    }
    await connected();
    setDone(true);
    return false;
  };
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="connect-agent" title={moving ? `Save ${name} to your account` : `Connect ${name}`} keep="Cancel"
      action={state === "error" ? "Try again" : moving ? "Save to your account" : `Connect ${name}`} running="Saving…" canAct={secret.trim().length > 0} onAction={send}>
      {moving && <p className="m-0">{name} already works here, from a sign-in kept inside this runtime by an earlier Quark. Sign-ins are now kept with your Quark Cloud account instead, and that one moves there by itself within five minutes. To save one now, paste a new {agent.command ? "token" : "key"}.</p>}
      <p className="m-0 text-dim">Quark uses your own {agent.what} for your projects. It is stored sealed, and only your projects can use it.</p>
      {agent.command && (
        <div className="flex flex-col gap-1.5">
          <span className="font-medium">1. On your computer, run</span>
          <CopyField label="Command to run" value={agent.command} />
        </div>
      )}
      <div className="flex flex-col gap-1.5">
        <span className="font-medium">{agent.command ? "2. " : ""}{agent.steps}</span>
        <SecretField label={`Your ${agent.what}`} value={secret} onChange={(v) => { setSecret(v); if (state === "error") { setState("idle"); setRefused(null); } }}
          state={state} error={refused} testid="connect-secret" />
      </div>
      {switchTo && <button type="button" className="self-start text-accent underline" onClick={switchTo.go} data-testid={switchTo.testid}>{switchTo.label}</button>}
    </Dialog>
  );
}
